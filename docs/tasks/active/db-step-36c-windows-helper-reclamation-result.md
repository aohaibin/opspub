# 36C Windows launcher 资源回收结果

本批只修改 `src-tauri/db-agent-candidate/windows-launcher/src/lib.rs` 和同目录的 `tests.rs`，另新增本报告。未接入生产 Agent、helper、DB Broker、凭据或驱动，未启用 DB2、DM、KingbaseES。未暂存、提交或推送。

## 根因与修复

原 `close()` 先执行 `drop(self.job.take())`，再调用 `finish()`。后者只在 Job 仍存在时查询活动成员，因此关闭路径跳过了空 Job 确认。原 `finish()` 也在 profile 删除前释放了 Job，删除失败后无法保留完整回收状态。

- 显式关闭按终止 Job、确认进程退出、确认 Job 活动成员为零、删除 profile、释放进程和 Job 句柄的顺序执行。自然等待无需先终止。完成后缓存退出码，PID 取自创建结果。
- 显式回收失败时返回错误，调用方保留对象即可重试。等待退出超时仍可取消。Job 持续非空超时后，再次显式关闭会主动终止剩余成员。profile 删除失败仅重试删除。
- `cancel()` 终止 Job 失败时，用本次启动持有的进程句柄回退。回退仍须确认退出、空 Job 和 profile 清理。成功保留原取消错误，失败同时报告清理错误。启动核验失败仍优先终止挂起进程。
- `Drop` 尽力清理，保留 `KILL_ON_JOB_CLOSE` 兜底。只有显式回收成功可证明完成。析构后无法重试，未调整进程等待和 Job 等待各 10 秒的上限。

## Windows 定向验证

在仓库根目录用 PowerShell 执行，临时目录仅对该测试进程及其子进程生效。

```powershell
$env:TEMP='E:/huancun/codex/opspub/renwu/db-step-36c-windows-helper-reclamation/scratch'
$env:TMP=$env:TEMP
New-Item -ItemType Directory -Force -Path $env:TEMP | Out-Null
cargo test --manifest-path src-tauri/db-agent-candidate/windows-launcher/Cargo.toml --locked --offline --target-dir E:/huancun/codex/opspub/target --lib tests::reclamation:: -- --test-threads=1
exit $LASTEXITCODE
```

最终退出码为 0，输出节选如下。

```text
    Finished `test` profile [unoptimized + debuginfo] target(s) in 8.45s
     Running unittests src\lib.rs (E:/huancun/codex/opspub/target\debug\deps\opspub_db_agent_windows_launcher-3e83201ca57bb59b.exe)

running 7 tests
test tests::reclamation::both_termination_attempts_can_fail_before_retry ... ok
test tests::reclamation::cancel_fallback_cannot_skip_failed_job_confirmation ... ok
test tests::reclamation::cancel_fallback_preserves_error_and_confirms_full_cleanup ... ok
test tests::reclamation::close_retries_each_failed_step_without_releasing_early ... ok
test tests::reclamation::natural_exit_needs_no_termination_and_timeout_allows_cancel ... ok
test tests::reclamation::occupied_job_blocks_cleanup_after_reported_exit ... ok
test tests::reclamation::startup_abort_fallback_and_drop_resume_cleanup ... ok

test result: ok. 7 passed; 0 failed; 0 ignored; 0 measured; 4 filtered out; finished in 10.01s
```

首轮 6 项通过。新增非空 Job 测试后，初版可运行的测试子进程夹具曾观察到活动成员数为 2，预期为 1，当轮 6 项通过、1 项失败。改为创建时就加入独占 Job 的挂起测试映像，不恢复线程。修订后 7 项通过，随后把超时后的主动终止交给 `close()`，最终复测结果见上。

真实 Windows 验证覆盖 Job 查询、非空超时、主动终止、挂起成员退出码和活动成员归零。测试额外保留 Job 观察句柄，排除依赖最后一个句柄关闭的情况。主进程退出事件、profile 删除和取消错误由测试替身注入。未执行依赖外部 helper 或环境探针的 4 项测试。本批不构成生产启动或真实 AppContainer profile 删除验收。
