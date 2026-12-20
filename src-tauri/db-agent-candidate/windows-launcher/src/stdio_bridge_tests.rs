use super::*;
use crate::{
    reference_frame::ReferenceFrame,
    stdio_bridge::{Binding, Bridge, PreparedLaunch, ReferenceChannel, StopMode},
};
use std::sync::mpsc;
use tokio_util::sync::CancellationToken;

fn binding() -> Binding {
    Binding {
        session: Uuid::new_v4(),
        transport: Uuid::new_v4(),
    }
}

fn offer() -> Vec<u8> {
    format!("{{\"connection_ref\":\"cr_{}\"}}", Uuid::new_v4()).into_bytes()
}

async fn start(mode: &str) -> io::Result<(Bridge, ReferenceChannel, Cleanup)> {
    let source =
        env::var_os("OPSPUB_REF_HELPER").ok_or_else(|| invalid("OPSPUB_REF_HELPER is required"))?;
    let mode = mode.to_string();
    let (cleanup_tx, cleanup_rx) = mpsc::sync_channel(1);
    let identity = binding();
    let mut bridge = Bridge::begin(identity, move || {
        let fixture = Fixture::new(PathBuf::from(source), None)?;
        fs::write(fixture.work.join("mode"), mode)?;
        let (profile, helper_dir, work_dir, cleanup) = fixture.parts();
        let expected_sha256 = cleanup.digest;
        cleanup_tx
            .send(cleanup)
            .map_err(|_| invalid("cleanup receiver closed"))?;
        Ok(PreparedLaunch {
            profile,
            helper_dir,
            expected_sha256,
            work_dir,
        })
    })?;
    let channel = bridge.take_channel().await?;
    let cleanup = cleanup_rx
        .recv_timeout(Duration::from_secs(5))
        .map_err(|_| invalid("fixture cleanup missing"))?;
    Ok((bridge, channel, cleanup))
}

async fn finish(mut bridge: Bridge, channel: ReferenceChannel, cleanup: Cleanup) -> io::Result<()> {
    let result = bridge.stop(StopMode::Close).await?;
    assert!(result.helper_code.is_some());
    assert_eq!(result.joined_io_workers, 3);
    assert_eq!(
        bridge.stop(StopMode::Cancel).await?.helper_code,
        result.helper_code
    );
    drop(channel);
    cleanup.verify()
}

#[tokio::test]
async fn canonical_roundtrip_drains_stderr_and_is_not_replayable() -> io::Result<()> {
    for mode in ["echo", "stderr"] {
        let (bridge, mut channel, cleanup) = start(mode).await?;
        let frame = offer();
        let id = channel.binding();
        let echoed = channel.exchange(
            id,
            &frame,
            Instant::now() + Duration::from_secs(5),
            &CancellationToken::new(),
        )?;
        assert_eq!(echoed.as_slice(), frame);
        assert!(channel
            .exchange(
                id,
                &offer(),
                Instant::now() + Duration::from_secs(5),
                &CancellationToken::new()
            )
            .is_err());
        finish(bridge, channel, cleanup).await?;
    }
    Ok(())
}

#[tokio::test]
async fn rejects_rebinding_before_sending_any_frame() -> io::Result<()> {
    for replace_session in [true, false] {
        let (bridge, mut channel, cleanup) = start("echo").await?;
        let mut wrong = channel.binding();
        if replace_session {
            wrong.session = Uuid::new_v4();
        } else {
            wrong.transport = Uuid::new_v4();
        }
        assert_eq!(
            channel
                .exchange(
                    wrong,
                    &offer(),
                    Instant::now() + Duration::from_secs(5),
                    &CancellationToken::new()
                )
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidData
        );
        finish(bridge, channel, cleanup).await?;
    }
    Ok(())
}

#[tokio::test]
async fn malformed_or_overlong_offers_exhaust_the_channel() -> io::Result<()> {
    for input in [b"{\"id\":1}".to_vec(), vec![b'x'; 1_000_000]] {
        let (bridge, mut channel, cleanup) = start("echo").await?;
        let id = channel.binding();
        assert!(channel
            .exchange(
                id,
                &input,
                Instant::now() + Duration::from_secs(5),
                &CancellationToken::new()
            )
            .is_err());
        assert!(channel
            .exchange(
                id,
                &offer(),
                Instant::now() + Duration::from_secs(5),
                &CancellationToken::new()
            )
            .is_err());
        finish(bridge, channel, cleanup).await?;
    }
    Ok(())
}

#[tokio::test]
async fn rejects_extra_fields_oversize_truncation_tail_and_replayed_response() -> io::Result<()> {
    for mode in [
        "extra-field",
        "oversize",
        "tail",
        "second-frame",
        "truncated",
        "different-ref",
    ] {
        let (bridge, mut channel, cleanup) = start(mode).await?;
        let id = channel.binding();
        let result = channel.exchange(
            id,
            &offer(),
            Instant::now() + Duration::from_secs(5),
            &CancellationToken::new(),
        );
        assert!(result.is_err(), "unexpected success for {mode}");
        assert!(channel
            .exchange(
                id,
                &offer(),
                Instant::now() + Duration::from_secs(5),
                &CancellationToken::new()
            )
            .is_err());
        finish(bridge, channel, cleanup).await?;
    }
    Ok(())
}

#[tokio::test]
async fn expired_or_excessive_reference_budget_is_rejected() -> io::Result<()> {
    for budget in [Duration::ZERO, Duration::from_secs(31)] {
        let (bridge, mut channel, cleanup) = start("echo").await?;
        let id = channel.binding();
        assert!(channel
            .exchange(
                id,
                &offer(),
                Instant::now() + budget,
                &CancellationToken::new()
            )
            .is_err());
        finish(bridge, channel, cleanup).await?;
    }
    Ok(())
}

#[tokio::test]
async fn response_timeout_and_cancel_are_bounded_even_without_eof() -> io::Result<()> {
    for mode in ["stall-read", "stall-response", "hold-output"] {
        let (bridge, mut channel, cleanup) = start(mode).await?;
        let before = Instant::now();
        let id = channel.binding();
        let error = channel
            .exchange(
                id,
                &offer(),
                before + Duration::from_millis(200),
                &CancellationToken::new(),
            )
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert!(before.elapsed() < Duration::from_secs(2));
        println!("mode={mode} timeout_ms={}", before.elapsed().as_millis());
        finish(bridge, channel, cleanup).await?;
    }
    let (bridge, mut channel, cleanup) = start("stall-response").await?;
    let cancel = CancellationToken::new();
    let signal = cancel.clone();
    let task = thread::spawn(move || {
        thread::sleep(Duration::from_millis(100));
        signal.cancel();
    });
    let before = Instant::now();
    let id = channel.binding();
    let error = channel
        .exchange(id, &offer(), before + Duration::from_secs(5), &cancel)
        .unwrap_err();
    task.join()
        .map_err(|_| invalid("cancellation fixture failed"))?;
    assert_eq!(error.kind(), io::ErrorKind::Interrupted);
    assert!(before.elapsed() < Duration::from_secs(2));
    println!("cancel_observed_ms={}", before.elapsed().as_millis());
    finish(bridge, channel, cleanup).await
}

#[tokio::test]
async fn cancelled_stop_future_can_resume_without_relaunching() -> io::Result<()> {
    let (mut bridge, channel, cleanup) = start("stall-read").await?;
    let mut stop = Box::pin(bridge.stop(StopMode::Cancel));
    let waker = std::task::Waker::noop();
    let mut context = std::task::Context::from_waker(waker);
    use std::future::Future;
    // 先投递一次停止，再放弃等待，下一次 stop 继续等待同一回执。
    let _ = stop.as_mut().poll(&mut context);
    drop(stop);
    let exit = bridge.stop(StopMode::Close).await?;
    assert_eq!(exit.joined_io_workers, 3);
    drop(channel);
    cleanup.verify()
}

#[test]
fn dropping_bridge_after_runtime_exit_reaps_without_async_runtime() -> io::Result<()> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()?;
    let (bridge, channel, cleanup) = runtime.block_on(start("stall-read"))?;
    drop(runtime);
    drop(bridge);
    drop(channel);
    let deadline = Instant::now() + Duration::from_secs(10);
    while cleanup.profile_folder.try_exists()? && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(20));
    }
    cleanup.verify()
}

#[tokio::test]
async fn startup_failure_is_reported_and_can_be_stopped() -> io::Result<()> {
    let mut bridge = Bridge::begin(binding(), || Err(invalid("synthetic preparation failure")))?;
    assert!(bridge.take_channel().await.is_err());
    assert!(bridge.take_channel().await.is_err());
    let exit = bridge.stop(StopMode::Close).await?;
    assert!(exit.helper_code.is_none());
    assert_eq!(exit.joined_io_workers, 0);
    Ok(())
}

#[test]
fn fixed_frame_contains_only_the_reference() {
    let frame = ReferenceFrame::decode(&offer()).unwrap();
    let value: Value = serde_json::from_slice(&frame.encode()).unwrap();
    assert_eq!(value.as_object().unwrap().len(), 1);
    assert!(value.get("connection_ref").is_some());
}

#[tokio::test]
async fn cancelled_startup_wait_preserves_the_original_channel() -> io::Result<()> {
    let source =
        env::var_os("OPSPUB_REF_HELPER").ok_or_else(|| invalid("OPSPUB_REF_HELPER is required"))?;
    let (cleanup_tx, cleanup_rx) = mpsc::sync_channel(1);
    let (allow_start, starting) = mpsc::sync_channel(1);
    let mut bridge = Bridge::begin(binding(), move || {
        starting
            .recv()
            .map_err(|_| invalid("fixture startup gate closed"))?;
        let fixture = Fixture::new(PathBuf::from(source), None)?;
        fs::write(fixture.work.join("mode"), "echo")?;
        let (profile, helper_dir, work_dir, cleanup) = fixture.parts();
        let expected_sha256 = cleanup.digest;
        cleanup_tx
            .send(cleanup)
            .map_err(|_| invalid("cleanup receiver closed"))?;
        Ok(PreparedLaunch {
            profile,
            helper_dir,
            expected_sha256,
            work_dir,
        })
    })?;
    let mut waiting = Box::pin(bridge.take_channel());
    use std::future::Future;
    let mut context = std::task::Context::from_waker(std::task::Waker::noop());
    assert!(waiting.as_mut().poll(&mut context).is_pending());
    drop(waiting);
    allow_start
        .send(())
        .map_err(|_| invalid("fixture startup gate closed"))?;
    let mut channel = bridge.take_channel().await?;
    assert!(bridge.take_channel().await.is_err());
    let cleanup = cleanup_rx
        .recv_timeout(Duration::from_secs(5))
        .map_err(|_| invalid("fixture cleanup missing"))?;
    let id = channel.binding();
    channel.exchange(
        id,
        &offer(),
        Instant::now() + Duration::from_secs(5),
        &CancellationToken::new(),
    )?;
    finish(bridge, channel, cleanup).await
}
