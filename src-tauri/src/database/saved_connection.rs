use std::sync::{Arc, TryLockError};
use std::time::Duration;

use tokio::sync::oneshot;
use tokio::time::{sleep_until, timeout_at, Instant};

use super::{load_database_connection, AppError, Connection, Database, DatabaseConnection};

fn read_after_start<T>(
    deadline: Instant,
    send_start: impl FnOnce() -> Result<(), ()>,
    read: impl FnOnce() -> Result<T, AppError>,
) -> Result<T, AppError> {
    if Instant::now() >= deadline || send_start().is_err() {
        return Err(AppError::SavedConnectionReadTimeout);
    }
    // 发送前可能被抢占，而异步侧尚未关闭接收端。成功送达的信号也必须在原截止内。
    if Instant::now() >= deadline {
        return Err(AppError::SavedConnectionReadTimeout);
    }
    read()
}

impl Database {
    pub(crate) async fn get_database_connection_until(
        self: &Arc<Self>,
        id: i64,
        deadline: Instant,
    ) -> Result<Option<DatabaseConnection>, AppError> {
        self.read_saved_when_available(deadline, move |conn| load_database_connection(conn, id))
            .await
    }

    async fn read_saved_when_available(
        self: &Arc<Self>,
        deadline: Instant,
        read: impl Fn(&Connection) -> Result<Option<DatabaseConnection>, AppError>
            + Send
            + Sync
            + 'static,
    ) -> Result<Option<DatabaseConnection>, AppError> {
        // 阻塞池排队期间只借用请求的弱引用。调用方取消即可释放数据库和读取操作。
        let request = Arc::new((Arc::clone(self), read));
        let mut delay = Duration::from_millis(5);
        while Instant::now() < deadline {
            // 同步锁没有异步唤醒接口。锁忙时只在调用方退避，不向阻塞池派发等待者。
            if !matches!(self.conn.try_lock(), Err(TryLockError::WouldBlock)) {
                let pending = Arc::downgrade(&request);
                let (start, mut started) = oneshot::channel();
                let task = tokio::task::spawn_blocking(move || {
                    let request = pending
                        .upgrade()
                        .ok_or(AppError::SavedConnectionReadTimeout)?;
                    let (db, read) = &*request;
                    // 预检后其他写入者可能抢先获得锁，仍只尝试一次。
                    let conn = match db.conn.try_lock() {
                        Ok(conn) => conn,
                        Err(TryLockError::WouldBlock) => return Ok(None),
                        Err(error) => return Err(AppError::Custom(error.to_string())),
                    };
                    read_after_start(deadline, || start.send(()), || read(&conn)).map(Some)
                });
                if timeout_at(deadline, &mut started).await.is_err() {
                    // 与获得锁并发时，关掉入口再确认谁先成功。已经开始的同步 SQL 仍须等它返回。
                    started.close();
                    if started.try_recv().is_err() {
                        task.abort();
                        return Err(AppError::SavedConnectionReadTimeout);
                    }
                }
                if let Some(row) = task
                    .await
                    .map_err(|_| AppError::Custom("读取连接任务异常结束".into()))??
                {
                    return Ok(row);
                }
            }
            sleep_until((Instant::now() + delay).min(deadline)).await;
            delay = (delay * 2).min(Duration::from_millis(50));
        }
        Err(AppError::SavedConnectionReadTimeout)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::CommandError;
    use crate::services::database_connection::DatabaseConnectionService;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::time::timeout;

    fn runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .max_blocking_threads(1)
            .enable_all()
            .build()
            .expect("single blocking worker")
    }

    // 使用真实的取锁和派发逻辑，计数点放在 SQL 入口，避免把返回值被丢弃误判为没有读取。
    async fn cancel_read(db: &Arc<Database>, reads: Arc<AtomicUsize>) {
        let read =
            db.read_saved_when_available(Instant::now() + Duration::from_secs(5), move |c| {
                reads.fetch_add(1, Ordering::SeqCst);
                load_database_connection(c, 1)
            });
        assert!(timeout(Duration::from_millis(50), read).await.is_err());
        assert_eq!(Arc::strong_count(db), 1);
    }

    #[test]
    fn cancelled_or_expired_wait_never_reads_after_unlock() {
        let db = Arc::new(Database::init(":memory:").expect("memory database"));
        let runtime = runtime();
        let reads = Arc::new(AtomicUsize::new(0));
        let lock = db.conn.lock().expect("hold connection");
        runtime.block_on(cancel_read(&db, reads.clone()));
        let counter = reads.clone();
        let error = runtime.block_on(async {
            db.read_saved_when_available(Instant::now() + Duration::from_millis(50), move |c| {
                counter.fetch_add(1, Ordering::SeqCst);
                load_database_connection(c, 1)
            })
            .await
            .expect_err("lock deadline")
        });
        assert!(matches!(error, AppError::SavedConnectionReadTimeout));
        let error = runtime
            .block_on(DatabaseConnectionService::test_saved(&db, 1))
            .expect_err("saved probe lock deadline");
        let command = CommandError::from(error);
        assert_eq!(command.code, "RESOURCE_CONNECT_TIMEOUT");
        assert!(command.message.contains("本地"));
        assert_eq!(Arc::strong_count(&db), 1);
        drop(lock);
        // 等运行时回收整个阻塞池，再断言没有延迟到解锁后执行的 SQL。
        drop(runtime);
        assert_eq!(reads.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn cancelled_queue_entry_does_not_resume_when_worker_is_free() {
        let db = Arc::new(Database::init(":memory:").expect("memory database"));
        let runtime = runtime();
        let reads = Arc::new(AtomicUsize::new(0));
        let (release, wait) = std::sync::mpsc::channel();
        let blocker = runtime.spawn_blocking(move || wait.recv_timeout(Duration::from_secs(3)));
        runtime.block_on(cancel_read(&db, reads.clone()));
        release.send(()).expect("release worker");
        runtime.block_on(blocker).expect("join").expect("released");
        runtime
            .block_on(runtime.spawn_blocking(|| ()))
            .expect("drain worker queue");
        drop(runtime);
        assert_eq!(reads.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn late_start_signal_cannot_authorize_a_read_even_with_an_open_receiver() {
        let runtime = runtime();
        let (start, mut started) = oneshot::channel();
        let mut reads = 0;
        let deadline = Instant::now() + Duration::from_millis(100);
        let result = read_after_start(
            deadline,
            || {
                // 只在发送前的检查通过后暂停，接收端保持开放且不轮询，复现过期信号成功入队。
                runtime.block_on(async { sleep_until(deadline).await });
                assert!(Instant::now() >= deadline);
                start.send(())
            },
            || {
                reads += 1;
                Ok(())
            },
        );
        started.try_recv().expect("expired signal was delivered");
        assert!(matches!(result, Err(AppError::SavedConnectionReadTimeout)));
        assert_eq!(reads, 0);
    }

    #[test]
    fn queued_read_expires_before_the_only_worker_is_free() {
        let db = Arc::new(Database::init(":memory:").expect("memory database"));
        let runtime = runtime();
        let reads = Arc::new(AtomicUsize::new(0));
        let counter = reads.clone();
        let (release, wait) = std::sync::mpsc::channel();
        let blocker = runtime.spawn_blocking(move || wait.recv_timeout(Duration::from_secs(3)));
        let result = runtime.block_on(async {
            db.read_saved_when_available(Instant::now() + Duration::from_millis(100), move |c| {
                counter.fetch_add(1, Ordering::SeqCst);
                load_database_connection(c, 1)
            })
            .await
        });
        assert!(matches!(result, Err(AppError::SavedConnectionReadTimeout)));
        assert!(!blocker.is_finished());
        assert_eq!(Arc::strong_count(&db), 1);
        release
            .send(())
            .expect("release worker after internal deadline");
        runtime.block_on(blocker).expect("join").expect("released");
        runtime
            .block_on(runtime.spawn_blocking(|| ()))
            .expect("drain worker queue");
        assert_eq!(reads.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn saved_probe_succeeds_when_the_lock_is_released_in_time() {
        let db = Arc::new(Database::init(":memory:").expect("memory database"));
        let file = tempfile::NamedTempFile::new().expect("temporary SQLite file");
        let input = serde_json::from_value(serde_json::json!({
            "name": "local fixture", "engine": "sqlite", "serverId": 0,
            "host": file.path(), "port": 0
        }))
        .expect("SQLite input");
        let saved = DatabaseConnectionService::create(&db, input).expect("create fixture");
        let runtime = runtime();
        let lock = db.conn.lock().expect("hold connection");
        let mut probe = Box::pin(DatabaseConnectionService::test_saved(&db, saved.id));
        runtime.block_on(async {
            assert!(timeout(Duration::from_millis(50), &mut probe)
                .await
                .is_err());
        });
        drop(lock);
        assert!(runtime.block_on(probe).expect("saved probe").ok);
    }
}
