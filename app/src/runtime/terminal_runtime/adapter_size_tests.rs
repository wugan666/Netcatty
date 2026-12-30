use super::*;
use std::time::Duration;

/// Delivers the first size late, like a busy connection does.
#[derive(Default)]
struct SlowFirstSize {
    calls: Mutex<usize>,
    seen: Mutex<Vec<(u16, u16)>>,
}

#[async_trait::async_trait]
impl TerminalTransport for SlowFirstSize {
    fn session_id(&self) -> &str {
        "fixture"
    }
    fn events(&self) -> async_channel::Receiver<TransportEvent> {
        async_channel::bounded(1).1
    }
    async fn write(&self, _: Bytes) -> Result<(), TransportError> {
        Ok(())
    }
    async fn resize(&self, cols: u16, rows: u16) -> Result<(), TransportError> {
        let first = {
            let mut calls = self.calls.lock();
            *calls += 1;
            *calls == 1
        };
        if first {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        self.seen.lock().push((cols, rows));
        Ok(())
    }
    async fn interrupt(&self) -> Result<(), TransportError> {
        Ok(())
    }
    async fn exec_one_shot(&self, _: &str) -> Result<netcatty_transport::ExecOutput, TransportError> {
        Err(TransportError::Unsupported("fixture".into()))
    }
    async fn close(&self) -> Result<(), TransportError> {
        Ok(())
    }
}

#[test]
fn the_size_on_screen_wins_over_a_late_initial_size() {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    rt.block_on(async {
        let adapter = LiveTerminalAdapter::new_with_hooks(rt.handle().clone(), "fixture".into(), None);
        let transport = Arc::new(SlowFirstSize::default());
        adapter.attach_transport(transport.clone());
        tokio::time::sleep(Duration::from_millis(5)).await;
        adapter.resize(120, 36);
        tokio::time::sleep(Duration::from_millis(200)).await;
        let seen = transport.seen.lock().clone();
        assert!(seen.contains(&(80, 24)), "{seen:?}");
        assert_eq!(seen.last(), Some(&(120, 36)), "{seen:?}");
    });
}
