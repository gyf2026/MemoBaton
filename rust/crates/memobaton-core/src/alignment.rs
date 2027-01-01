//! Use the transcript as the source of truth. Only borrow timing when every
//! spoken character is accounted for, including changes in case and punctuation.
use super::AsrUtterance;
use serde_json::Value;

pub(crate) fn words(
    text: &str,
    lang: Option<String>,
    duration: u64,
    json: &Value,
) -> Option<Vec<AsrUtterance>> {
    let mut tokens = Vec::new();
    if let Some(rows) = json["words"].as_array().filter(|rows| !rows.is_empty()) {
        for row in rows {
            let start = row["start"].as_f64()? * 1000.;
            let end = row["end"].as_f64()? * 1000.;
            if start < 0.
                || end <= start
                || start >= duration as f64
                || end > duration as f64 + 100.
            {
                return None;
            }
            tokens.push((
                row["word"].as_str()?,
                start.round() as u64,
                Some((end.round() as u64).min(duration)),
            ));
        }
    } else {
        let raw = json["tokens"].as_array()?;
        let times = json["timestamps"].as_array()?;
        if raw.len() != times.len() {
            return None;
        }
        for (token, start) in raw.iter().zip(times) {
            let token = token.as_str()?;
            if token.starts_with("<|") && token.ends_with("|>") {
                continue;
            }
            let start = (start.as_f64()? * 1000.).round() as u64;
            if start > duration {
                return None;
            }
            tokens.push((token, start, None));
        }
    }
    if tokens.windows(2).any(|p| p[0].1 > p[1].1) {
        return None;
    }
    let mut source = text.char_indices().filter(|(_, c)| c.is_alphanumeric());
    let mut out = Vec::<AsrUtterance>::new();
    let mut cursor = 0;
    for (i, &(token, start, end)) in tokens.iter().enumerate() {
        let mut letters = token.chars().filter(|c| c.is_alphanumeric()).peekable();
        if letters.peek().is_none() {
            continue;
        }
        let mut offset = 0;
        for (k, c) in letters.enumerate() {
            let (at, ch) = source.next()?;
            if ch.to_lowercase().ne(c.to_lowercase()) {
                return None;
            }
            if k == 0 {
                offset = at
            }
        }
        if let Some(prev) = out.last_mut() {
            // Opening punctuation stays with the next speaker.
            let prefix = text[cursor..offset]
                .trim_end_matches(['“', '‘', '（', '「', '『', '《', '【', '(']);
            prev.text = prefix.to_owned();
            cursor += prefix.len();
        }
        let end =
            end.unwrap_or_else(|| tokens.get(i + 1).map_or(duration, |t| t.1).min(start + 400));
        out.push(AsrUtterance {
            start_ms: start,
            end_ms: end,
            text: String::new(),
            language: lang.clone(),
        });
    }
    if source.next().is_some() {
        return None;
    }
    out.last_mut()?.text = text[cursor..].to_owned();
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn complete_alignment_only_and_no_punctuation_track() {
        let mut json = serde_json::json!({"words":[],"tokens":["<|zh|>","“","你","好","。","▁hi","!”"],"timestamps":[0.,0.,0.1,0.3,0.7,2.,2.3]});
        let text = "“你好， Hi!”";
        let got = words(text, None, 2500, &json).unwrap();
        assert_eq!(got.len(), 3);
        assert_eq!(got[1].end_ms, 700);
        assert_eq!(got[2].start_ms, 2000);
        assert_eq!(
            got.iter().map(|w| w.text.as_str()).collect::<String>(),
            text
        );
        json["timestamps"][3] = serde_json::json!(2.5);
        assert!(words(text, None, 2500, &json).is_none());
        let cloud = serde_json::json!({"words":[{"start":0,"end":1,"word":"你好"},{"start":2,"end":3,"word":"再见"}]});
        let got = words("你好， 再见！", None, 3000, &cloud).unwrap();
        assert_eq!(got[0].text, "你好， ");
        assert_eq!(got[1].text, "再见！");
        assert!(words("你好， 再见！遗漏", None, 3000, &cloud).is_none());
    }
}
