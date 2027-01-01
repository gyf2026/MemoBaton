//! Run Pyannote segmentation directly. Sherpa 1.12.7's downstream clustering
//! can abort on overlap-only speakers and pools separate turns before identity
//! checks. Leave clustering to the existing CAM++ extractor and session tracks.
use crate::onnx_embed::{OrtSession, ORT_LIB_NAME};
use std::path::Path;

// Pyannote segmentation 3.0 metadata, 16 kHz mono. Its powerset classes
// represent silence, three single speakers and three overlapping pairs.
const WINDOW: usize = 160000;
const FIELD: usize = 991;
const STRIDE: usize = 270;
const FRAMES: usize = (WINDOW - FIELD) / STRIDE + 1;
const MASKS: [u8; 7] = [0, 1, 2, 4, 3, 5, 6];

struct Diarizer(OrtSession);

impl Diarizer {
    fn load(runtime: &Path, path: &Path) -> Option<Self> {
        let engine = OrtSession::open(path, runtime).ok()?;
        // Check the actual contract before accepting an installed model.
        engine
            .frame_scores::<7>(&mut vec![0.; WINDOW], FRAMES)
            .ok()?;
        Some(Self(engine))
    }
    fn run(&self, samples: &[f32]) -> Option<Spans> {
        let n = samples.len();
        if n < FIELD {
            return None;
        }
        let frames = (n - FIELD) / STRIDE + 1;
        let mut result = vec![(false, false, false); frames];
        let mut start = 0;
        let mut offset = 0;
        loop {
            let mut input = vec![0.; WINDOW];
            let take = (n - start * STRIDE).min(WINDOW);
            input[..take].copy_from_slice(&samples[start * STRIDE..][..take]);
            let scores = self.0.frame_scores::<7>(&mut input, FRAMES).ok()?;
            let next = (start + FRAMES / 2).min(frames.saturating_sub(FRAMES));
            let end = if next == start {
                frames
            } else {
                (start + FRAMES + next) / 2
            };
            // Class numbers are local to a window. Use only transitions
            // observed within one window, from the most central prediction.
            let mut previous = 0;
            for (i, row) in scores.iter().enumerate().take(frames - start) {
                let class = row.iter().enumerate().max_by(|a, b| a.1.total_cmp(b.1))?.0;
                let mask = MASKS[class];
                // A soft syllable may be picked up in just one window. Keep
                // activity from either view, but never compare raw IDs across views.
                let frame = &mut result[i + start];
                frame.0 |= mask != 0;
                if (offset..end).contains(&(i + start)) {
                    frame.1 = mask.count_ones() > 1;
                    frame.2 = previous != 0 && mask != 0 && mask & previous == 0;
                }
                if mask.count_ones() == 1 {
                    previous = mask
                }
            }
            if next == start {
                break;
            }
            start = next;
            offset = end;
        }
        Some(segments(&result, n))
    }
}

fn segments(frames: &[(bool, bool, bool)], samples: usize) -> Spans {
    let time = |k: usize| (k * STRIDE + FIELD / 2) / 16;
    let mut spans = vec![];
    let mut id = 0;
    let mut push = |a: usize, b: usize, overlap: bool| {
        let end = if b == frames.len() {
            samples / 16
        } else {
            time(b)
        };
        // Preserve isolated short VAD hits for local ASR confirmation. Never
        // build an embedding from a 90 ms blip or a brief overlap.
        if end >= time(a) + if overlap { 250 } else { 90 } {
            spans.push((time(a), end, id));
            id += 1;
        }
    };
    for overlap in [false, true] {
        let mut first = None;
        let mut last = 0;
        for (i, &(speech, mixed, change)) in frames.iter().enumerate() {
            if !speech || (overlap && !mixed) {
                continue;
            }
            if let Some(a) = first {
                let min_gap = if overlap { 80 } else { 300 };
                if change || time(i) - time(last) >= min_gap {
                    push(a, last, overlap);
                    first = None;
                }
            }
            first.get_or_insert(i);
            last = i + 1;
        }
        if let Some(a) = first {
            push(a, last, overlap);
        }
    }
    spans.sort_unstable();
    spans
}

// Sherpa's native clustering can terminate the process on overlapping voices.
// Keep the model warm behind anonymous pipes. The helper receives no database,
// credentials, network client or server configuration.
use std::io::{self, BufRead, BufReader, Read, Write};
use std::process::{Child, Command, Stdio};
use std::sync::{mpsc, OnceLock};
use std::time::Duration;
static EXECUTABLE: OnceLock<std::path::PathBuf> = OnceLock::new();
const HELPER: &str = "--internal-speech-diarizer";
const MAX_PCM: usize = 32_000 * 60 * 10;
type Spans = Vec<(usize, usize, i32)>;

pub fn initialize_speech_helper() -> io::Result<bool> {
    let mut args = std::env::args_os().skip(1);
    if args.next().as_deref() != Some(std::ffi::OsStr::new(HELPER)) {
        if let Ok(path) = std::env::current_exe() {
            let _ = EXECUTABLE.set(path);
        }
        return Ok(false);
    }
    let files = args.map(std::path::PathBuf::from).collect::<Vec<_>>();
    let engine = match files.as_slice() {
        [runtime, seg] => Diarizer::load(runtime, seg),
        // The standalone diagnostic harness passes the Sherpa file and both
        // weights. Only segmentation runs here, never a second CAM++ model.
        [lib, seg, _] => lib
            .parent()
            .and_then(|dir| Diarizer::load(&dir.join(ORT_LIB_NAME), seg)),
        _ => return Err(io::ErrorKind::InvalidInput.into()),
    }
    .ok_or(io::ErrorKind::InvalidData)?;
    let mut input = io::stdin().lock();
    let mut output = io::stdout().lock();
    writeln!(output, "ready")?;
    output.flush()?;
    let mut size = [0; 4];
    while input.read_exact(&mut size).is_ok() {
        let n = u32::from_le_bytes(size) as usize;
        if n > MAX_PCM || n % 2 != 0 {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let mut pcm = vec![0; n];
        input.read_exact(&mut pcm)?;
        let spans = engine
            .run(&super::normalized_samples(&pcm))
            .unwrap_or_default();
        serde_json::to_writer(&mut output, &spans)?;
        writeln!(output)?;
        output.flush()?;
    }
    Ok(true)
}

pub(super) struct Worker(Backend);
enum Backend {
    Embedded(Diarizer),
    Isolated(Pipe),
}

struct Pipe {
    child: Child,
    request: mpsc::Sender<Vec<u8>>,
    response: mpsc::Receiver<Spans>,
}

impl Drop for Pipe {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Worker {
    pub(super) fn start(runtime: &Path, seg: &Path) -> Option<Self> {
        // Embedded hosts do not provide a CLI. They use the same bounded
        // ONNX inference as the helper, without the unsafe Sherpa clustering.
        let Some(exe) = EXECUTABLE.get() else {
            return Some(Self(Backend::Embedded(Diarizer::load(runtime, seg)?)));
        };
        let mut command = Command::new(exe);
        command.arg(HELPER).args([runtime, seg]).env_clear();
        // The Windows runtime requires a writable temporary directory.
        #[cfg(windows)]
        {
            let temp = std::env::temp_dir();
            command.env("TEMP", &temp).env("TMP", &temp);
        }
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        let (request, rx) = mpsc::channel::<Vec<u8>>();
        let (tx, response) = mpsc::channel();
        let mut input = child.stdin.take()?;
        let mut output = BufReader::new(child.stdout.take()?);
        let worker = Pipe {
            child,
            request,
            response,
        };
        // Bound both pipe writes and reads, including model initialization.
        std::thread::Builder::new()
            .name("speech-diarizer".into())
            .spawn(move || -> Option<()> {
                let mut line = String::new();
                output.read_line(&mut line).ok()?;
                if line.trim() != "ready" {
                    return None;
                }
                tx.send(Vec::new()).ok()?;
                while let Ok(pcm) = rx.recv() {
                    input.write_all(&(pcm.len() as u32).to_le_bytes()).ok()?;
                    input.write_all(&pcm).ok()?;
                    line.clear();
                    output.by_ref().take(1 << 22).read_line(&mut line).ok()?;
                    tx.send(serde_json::from_str(&line).ok()?).ok()?;
                }
                Some(())
            })
            .ok()?;
        worker.response.recv_timeout(Duration::from_secs(30)).ok()?;
        Some(Self(Backend::Isolated(worker)))
    }

    pub(super) fn process(&mut self, pcm: &[u8]) -> Option<Spans> {
        if pcm.len() > MAX_PCM {
            return Some(vec![]);
        }
        match &mut self.0 {
            Backend::Embedded(d) => d.run(&super::normalized_samples(pcm)),
            Backend::Isolated(pipe) => {
                pipe.request.send(pcm.to_vec()).ok()?;
                pipe.response.recv_timeout(Duration::from_secs(90)).ok()
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn independent_pauses_preserve_distinct_turns_and_an_isolated_voice() {
        let quiet = (false, false, false);
        let voice = (true, false, false);
        let frames = [
            vec![voice; 120],
            vec![quiet; 28],
            vec![voice; 9],
            vec![quiet; 42],
            vec![voice; 150],
        ]
        .concat();
        let spans = segments(&frames, frames.len() * STRIDE + FIELD);
        assert_eq!(spans.len(), 3);
        assert!(spans[1].1 - spans[1].0 < 250);
        assert!(spans[0].1 < spans[1].0 && spans[1].1 < spans[2].0);
    }

    #[test]
    fn keep_overlap_inside_main_track_and_split_on_turn_change() {
        let mut frames = vec![(true, false, false); 280];
        frames[60..87].fill((true, true, false));
        frames[180].2 = true;
        let spans = segments(&frames, frames.len() * STRIDE + FIELD);
        assert_eq!(spans.len(), 3);
        assert!(spans[0].0 < spans[1].0 && spans[1].1 < spans[0].1);
        assert_eq!(spans[0].1, spans[2].0);
    }
}
