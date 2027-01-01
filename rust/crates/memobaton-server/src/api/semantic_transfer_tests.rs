use super::until_semantic_pause;
use memobaton_core::{guided, plugins::PluginManager, store::Store};
use std::{sync::Arc, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    time::timeout,
};

#[tokio::test]
async fn paused_startup_never_falls_back_after_503() {
    for case in [
        "disable",
        "low_power",
        "config",
        "resume",
        "active",
        "explicit",
    ] {
        let dir = std::env::temp_dir().join(format!(
            "semantic-pause-{}-{case}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap()
        ));
        let store = Arc::new(Store::open(&dir, false).unwrap());
        let mgr = PluginManager::new(store, "test", false);
        let pause = (case != "explicit").then(|| mgr.semantic_download_pause());
        let first = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let backup = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let urls = [
            format!("http://{}", first.local_addr().unwrap()),
            format!("http://{}", backup.local_addr().unwrap()),
        ];
        let path = dir.clone();
        let task = tokio::spawn(async move {
            let transfer = guided::download_builtin_model_to_staging_with_base_urls(
                &path,
                &guided::BUILTIN_SEMANTIC_SPEC,
                &urls,
                |_, _| {},
            );
            until_semantic_pause(pause, transfer).await
        });
        let wait = Duration::from_secs(3);
        let (mut socket, _) = timeout(wait, first.accept()).await.unwrap().unwrap();
        let mut buf = [0; 1024];
        assert!(timeout(wait, socket.read(&mut buf)).await.unwrap().unwrap() > 0);
        match case {
            "disable" => {
                mgr.disable("semantic").unwrap();
            }
            "low_power" | "explicit" => {
                mgr.set_low_power(true).unwrap();
            }
            "config" => {
                mgr.set_plugin_config("semantic", serde_json::json!({"enabled": false}))
                    .unwrap();
            }
            "resume" => {
                mgr.set_low_power(true).unwrap();
                mgr.set_low_power(false).unwrap();
            }
            _ => {}
        }
        let failure = b"HTTP/1.1 503 Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
        let _ = socket.write_all(failure).await;
        drop(socket);
        if matches!(case, "active" | "explicit") {
            let (mut fallback, _) = timeout(wait, backup.accept()).await.unwrap().unwrap();
            fallback.read_exact(&mut buf[..3]).await.unwrap();
            assert_eq!(&buf[..3], b"GET");
            fallback.write_all(failure).await.unwrap();
            assert!(timeout(wait, task)
                .await
                .unwrap()
                .unwrap()
                .unwrap()
                .is_err());
        } else {
            assert!(
                timeout(wait, task).await.unwrap().unwrap().is_none(),
                "{case}"
            );
            assert!(timeout(Duration::from_millis(50), backup.accept())
                .await
                .is_err());
        }
        assert!(!dir.join("models").read_dir().unwrap().any(|e| e
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".staging-")));
        drop(mgr);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
