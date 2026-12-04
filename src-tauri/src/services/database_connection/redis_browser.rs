use std::collections::HashSet;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use ring::{hmac, rand::SystemRandom};

use crate::error::AppError;
use crate::models::{RedisKeyDetail, RedisKeyPage, RedisScanPosition};

use super::shell_quote;

const PAGE_SIZE: usize = 50;
const SCAN_PAGE_BUDGET: u16 = 100;
const TEXT_LIMIT: usize = 1024;
pub(super) const SCAN_OUTPUT_LIMIT: usize = 256 * 1024;
const VALUE_LIMIT: usize = 4 * 1024;

pub(super) fn rejects_json_option(stderr: &[u8]) -> bool {
    String::from_utf8_lossy(stderr).lines().any(|line| {
        let line = line.trim().to_ascii_lowercase();
        [
            "unrecognized option or bad number of args for:",
            "unrecognized option",
            "unknown option",
            "invalid option",
        ]
        .into_iter()
        .filter_map(|prefix| line.strip_prefix(prefix))
        .map(|argument| argument.trim_start_matches(':').trim())
        .any(|argument| matches!(argument, "--json" | "'--json'" | "\"--json\""))
    })
}

pub(super) fn validate_text(text: &str) -> Result<(), AppError> {
    if text.len() > TEXT_LIMIT || text.contains('\0') {
        return Err(AppError::InvalidInput(
            "Redis 键或匹配模式超过 1024 字节或包含 NUL".into(),
        ));
    }
    Ok(())
}

pub(super) fn output_too_large() -> AppError {
    AppError::ResourceUnsupported("Redis 返回超过浏览上限。请缩小搜索范围或使用值预览。".into())
}

fn invalid_response() -> AppError {
    AppError::ResourceUnsupported(
        "Redis 返回格式不受支持。请检查 redis-cli JSON 支持及键编码。".into(),
    )
}

pub(super) struct ReadLimit {
    remaining: usize,
    started: Instant,
}

impl ReadLimit {
    pub(super) fn new(remaining: usize) -> Self {
        Self {
            remaining,
            started: Instant::now(),
        }
    }

    pub(super) fn expired(&self) -> bool {
        self.started.elapsed() >= Duration::from_secs(5)
    }

    pub(super) fn accept(&mut self, count: usize) -> Result<(), AppError> {
        self.remaining = self
            .remaining
            .checked_sub(count)
            .ok_or_else(output_too_large)?;
        Ok(())
    }
}

fn scan_position_error() -> AppError {
    AppError::InvalidInput("Redis 扫描位置无效，请重新搜索".into())
}

fn scan_signing_key() -> Result<&'static hmac::Key, AppError> {
    static KEY: OnceLock<Option<hmac::Key>> = OnceLock::new();
    KEY.get_or_init(|| hmac::Key::generate(hmac::HMAC_SHA256, &SystemRandom::new()).ok())
        .as_ref()
        .ok_or_else(|| AppError::Custom("无法初始化 Redis 扫描位置".into()))
}

// 游标预算由后端签名，客户端不能修改页数或把续页位置用于另一搜索。
fn scan_position_payload(
    connection_id: i64,
    pattern: &str,
    position: &RedisScanPosition,
) -> Vec<u8> {
    let mut payload = Vec::with_capacity(19 + position.cursor.len() + pattern.len());
    payload.extend_from_slice(&connection_id.to_be_bytes());
    payload.extend_from_slice(&(position.offset as u64).to_be_bytes());
    payload.extend_from_slice(&position.pages_scanned.to_be_bytes());
    payload.push(position.cursor.len() as u8);
    payload.extend_from_slice(position.cursor.as_bytes());
    payload.extend_from_slice(pattern.as_bytes());
    payload
}

fn start_or_resume(
    connection_id: i64,
    pattern: &str,
    position: Option<RedisScanPosition>,
) -> Result<(u64, usize, u16), AppError> {
    let Some(position) = position else {
        return Ok((0, 0, 0));
    };
    if position.cursor.len() > 20
        || position.offset > SCAN_OUTPUT_LIMIT
        || !(1..SCAN_PAGE_BUDGET).contains(&position.pages_scanned)
        || position.signature.len() != 43
    {
        return Err(scan_position_error());
    }
    let cursor = position
        .cursor
        .parse::<u64>()
        .map_err(|_| scan_position_error())?;
    let signature = URL_SAFE_NO_PAD
        .decode(&position.signature)
        .map_err(|_| scan_position_error())?;
    hmac::verify(
        scan_signing_key()?,
        &scan_position_payload(connection_id, pattern, &position),
        &signature,
    )
    .map_err(|_| scan_position_error())?;
    Ok((cursor, position.offset, position.pages_scanned))
}

pub(super) fn scan_page(
    connection_id: i64,
    pattern: &str,
    position: Option<RedisScanPosition>,
    password: Option<&str>,
    mut run: impl FnMut(&str, usize) -> Result<Vec<u8>, AppError>,
) -> Result<RedisKeyPage, AppError> {
    validate_text(pattern)?;
    let (cursor, offset, pages_scanned) = start_or_resume(connection_id, pattern, position)?;
    let args = format!(
        "--json SCAN {cursor} MATCH {} COUNT {PAGE_SIZE}",
        shell_quote(pattern),
    );
    let output = run(&args, SCAN_OUTPUT_LIMIT)?;
    ReadLimit::new(SCAN_OUTPUT_LIMIT).accept(output.len())?;
    let (next_cursor, keys): (String, Vec<String>) =
        serde_json::from_slice(&output).map_err(|_| invalid_response())?;
    let next = next_cursor.parse::<u64>().map_err(|_| invalid_response())?;

    // COUNT 是提示。同一批超出页面时，用该批游标和偏移继续，不能直接跳到下一批。
    let end = (offset + PAGE_SIZE).min(keys.len());
    let continuation = if end < keys.len() {
        Some((cursor, end))
    } else if next != 0 {
        Some((next, 0))
    } else {
        None
    };
    let pages_scanned = pages_scanned + 1;
    let budget_exhausted = continuation.is_some() && pages_scanned == SCAN_PAGE_BUDGET;
    let next_position = match continuation {
        Some((cursor, offset)) if !budget_exhausted => {
            let mut position = RedisScanPosition {
                cursor: cursor.to_string(),
                offset,
                pages_scanned,
                signature: String::new(),
            };
            let payload = scan_position_payload(connection_id, pattern, &position);
            position.signature = URL_SAFE_NO_PAD.encode(hmac::sign(scan_signing_key()?, &payload));
            Some(position)
        }
        _ => None,
    };
    let mut seen = HashSet::new();
    let mut omitted_keys = 0;
    let mut page_keys = Vec::new();
    let password = password.filter(|value| !value.is_empty());
    for key in keys.into_iter().skip(offset).take(PAGE_SIZE) {
        if validate_text(&key).is_err() || password.is_some_and(|value| key.contains(value)) {
            omitted_keys += 1;
        } else if seen.insert(key.clone()) {
            page_keys.push(key);
        }
    }
    Ok(RedisKeyPage {
        keys: page_keys,
        next_position,
        omitted_keys,
        budget_exhausted,
    })
}

fn read_line(output: &[u8]) -> Result<&[u8], AppError> {
    output.strip_suffix(b"\n").ok_or_else(invalid_response)
}

fn getrange_args(key: &str) -> String {
    // GETRANGE 上界包含在返回内，多请求一个字节以判断是否为完整值。
    format!("--raw GETRANGE {} 0 {VALUE_LIMIT}", shell_quote(key))
}

pub(super) fn inspect_key(
    key: &str,
    password: Option<&str>,
    mut run: impl FnMut(&str, usize) -> Result<Vec<u8>, AppError>,
) -> Result<RedisKeyDetail, AppError> {
    validate_text(key)?;
    let quoted_key = shell_quote(key);
    let output = run(&format!("--raw TYPE {quoted_key}"), 128)?;
    let key_type = std::str::from_utf8(read_line(&output)?).map_err(|_| invalid_response())?;
    if key_type == "none" {
        return Ok(missing_key());
    }
    if key_type.is_empty()
        || key_type.len() > 64
        || !key_type
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
    {
        return Err(invalid_response());
    }
    let output = run(&format!("--raw TTL {quoted_key}"), 64)?;
    let ttl_seconds = std::str::from_utf8(read_line(&output)?)
        .ok()
        .and_then(|value| value.parse::<i64>().ok())
        .filter(|value| *value >= -2)
        .ok_or_else(invalid_response)?;
    if ttl_seconds == -2 {
        return Ok(missing_key());
    }
    let (value, truncated) = if key_type == "string" {
        let output = run(&getrange_args(key), VALUE_LIMIT + 2)?;
        ReadLimit::new(VALUE_LIMIT + 2).accept(output.len())?;
        let bytes = read_line(&output)?;
        let truncated = bytes.len() > VALUE_LIMIT;
        let preview = &bytes[..bytes.len().min(VALUE_LIMIT)];
        let text = match std::str::from_utf8(preview) {
            Ok(text) => Some(text),
            Err(error) if truncated && error.error_len().is_none() => {
                std::str::from_utf8(&preview[..error.valid_up_to()]).ok()
            }
            Err(_) => None,
        };
        match text {
            Some(text) => {
                let mut text = redact(text, password);
                let expanded = text.len() > VALUE_LIMIT;
                if expanded {
                    let mut end = VALUE_LIMIT;
                    while !text.is_char_boundary(end) {
                        end -= 1;
                    }
                    text.truncate(end);
                }
                (Some(text), truncated || expanded)
            }
            None => (None, truncated),
        }
    } else {
        (None, false)
    };
    Ok(RedisKeyDetail {
        key_type: redact(key_type, password),
        ttl_seconds,
        value,
        truncated,
    })
}

fn redact(text: &str, password: Option<&str>) -> String {
    match password.filter(|value| !value.is_empty()) {
        Some(password) => text.replace(password, "[REDACTED]"),
        None => text.to_string(),
    }
}

fn missing_key() -> RedisKeyDetail {
    RedisKeyDetail {
        key_type: "none".into(),
        ttl_seconds: -2,
        value: None,
        truncated: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scan_replays_overflow_then_advances_past_an_empty_batch() {
        let keys: Vec<_> = (0..PAGE_SIZE + 2)
            .map(|index| format!("fixture:{index}"))
            .collect();
        let mut replies = [
            (
                "--json SCAN 0 MATCH 'fixture:*' COUNT 50",
                serde_json::to_vec(&("18", &keys)).unwrap(),
            ),
            (
                "--json SCAN 0 MATCH 'fixture:*' COUNT 50",
                serde_json::to_vec(&("18", &keys)).unwrap(),
            ),
            (
                "--json SCAN 18 MATCH 'fixture:*' COUNT 50",
                br#"["18446744073709551615",[]]"#.to_vec(),
            ),
            (
                "--json SCAN 18446744073709551615 MATCH 'fixture:*' COUNT 50",
                br#"["0",["fixture:final"]]"#.to_vec(),
            ),
        ]
        .into_iter();
        let mut run = |args: &str, limit| {
            let (expected, output) = replies.next().expect("unexpected Redis command");
            assert_eq!(args, expected);
            assert_eq!(limit, SCAN_OUTPUT_LIMIT);
            Ok(output)
        };
        let first = scan_page(3, "fixture:*", None, None, &mut run).unwrap();
        assert_eq!(first.keys, keys[..PAGE_SIZE]);
        let overflow = first.next_position.unwrap();
        assert_eq!(
            (overflow.cursor.as_str(), overflow.offset),
            ("0", PAGE_SIZE)
        );
        assert_eq!(overflow.pages_scanned, 1);

        let second = scan_page(3, "fixture:*", Some(overflow), None, &mut run).unwrap();
        assert_eq!(second.keys, keys[PAGE_SIZE..]);
        assert_eq!(second.next_position.as_ref().unwrap().pages_scanned, 2);
        let third = scan_page(3, "fixture:*", second.next_position, None, &mut run).unwrap();
        assert!(third.keys.is_empty());
        let last = scan_page(3, "fixture:*", third.next_position, None, &mut run).unwrap();
        assert_eq!(last.keys, ["fixture:final"]);
        assert!(last.next_position.is_none());
        assert!(!last.budget_exhausted);
        assert!(replies.next().is_none());
    }

    #[test]
    fn scan_caps_empty_batches_at_100_and_a_new_search_resets_the_budget() {
        for natural_end in [false, true] {
            let mut position = None;
            for page_number in 1..=SCAN_PAGE_BUDGET {
                let last_page = page_number == SCAN_PAGE_BUDGET;
                let next_cursor = if last_page && natural_end { 0 } else { 1 };
                let page = scan_page(3, "*", position, None, |args, _| {
                    let cursor = u8::from(page_number != 1);
                    assert_eq!(args, format!("--json SCAN {cursor} MATCH '*' COUNT 50"));
                    Ok(format!(r#"["{next_cursor}",[]]"#).into_bytes())
                })
                .unwrap();
                assert_eq!(page.budget_exhausted, last_page && !natural_end);
                assert_eq!(
                    page.next_position
                        .as_ref()
                        .map(|position| position.pages_scanned),
                    (!last_page).then_some(page_number)
                );
                position = page.next_position;
            }
            assert!(position.is_none());
        }
        let fresh = scan_page(3, "*", None, None, |args, _| {
            assert_eq!(args, "--json SCAN 0 MATCH '*' COUNT 50");
            Ok(br#"["3",["fixture"]]"#.to_vec())
        })
        .unwrap();
        assert_eq!(fresh.next_position.unwrap().pages_scanned, 1);
        assert!(!fresh.budget_exhausted);
    }

    #[test]
    fn scan_rejects_reused_scope_and_modified_budget_before_transport() {
        let run = |_: &str, _| Ok(br#"["3",[]]"#.to_vec());
        let first = scan_page(3, "*", None, None, run).unwrap();
        let second = scan_page(3, "*", first.next_position, None, run).unwrap();
        let position = second.next_position.unwrap();
        let wrong_budget = RedisScanPosition {
            pages_scanned: 1,
            ..position.clone()
        };
        let exhausted = RedisScanPosition {
            pages_scanned: SCAN_PAGE_BUDGET,
            ..position.clone()
        };
        for (id, pattern, position) in [
            (3, "*", wrong_budget),
            (3, "*", exhausted),
            (4, "*", position.clone()),
            (3, "different:*", position),
        ] {
            assert!(matches!(
                scan_page(id, pattern, Some(position), None, |_, _| panic!(
                    "invalid continuation reached transport"
                )),
                Err(AppError::InvalidInput(_))
            ));
        }
    }

    #[test]
    fn scan_keeps_exact_text_keys_and_hides_unusable_or_sensitive_keys() {
        let pattern = "fixture ' literal:*";
        let keys = [
            "",
            "line\nbreak",
            "line\nbreak",
            "broken\0key",
            "sensitive:\"fixture\"",
        ];
        let output = serde_json::to_vec(&("0", keys)).unwrap();
        let page = scan_page(3, pattern, None, Some("\"fixture\""), |args, _| {
            assert_eq!(
                args,
                "--json SCAN 0 MATCH 'fixture '\\'' literal:*' COUNT 50"
            );
            Ok(output.clone())
        })
        .unwrap();
        assert_eq!(page.keys, ["", "line\nbreak"]);
        assert_eq!(page.omitted_keys, 2);
    }

    #[test]
    fn scan_rejects_oversized_and_malformed_data_with_fixed_errors() {
        for position in [
            RedisScanPosition {
                cursor: "18446744073709551616".into(),
                offset: 0,
                pages_scanned: 1,
                signature: "A".repeat(43),
            },
            RedisScanPosition {
                cursor: "1".into(),
                offset: SCAN_OUTPUT_LIMIT + 1,
                pages_scanned: 1,
                signature: "A".repeat(43),
            },
        ] {
            assert!(scan_page(3, "*", Some(position), None, |_, _| panic!(
                "invalid cursor reached transport"
            ))
            .is_err());
        }
        assert!(scan_page(3, "bad\0glob", None, None, |_, _| panic!(
            "invalid pattern reached transport"
        ))
        .is_err());
        for body in [
            b"unexpected fixture reply".to_vec(),
            vec![b'x'; SCAN_OUTPUT_LIMIT + 1],
        ] {
            let error = scan_page(3, "*", None, None, |_, _| Ok(body.clone())).unwrap_err();
            assert!(matches!(error, AppError::ResourceUnsupported(_)));
            assert!(!error.to_string().contains("fixture"));
        }
    }

    #[test]
    fn inspect_bounds_the_string_request_and_keeps_utf8_boundary() {
        let mut preview = vec![b'x'; VALUE_LIMIT - 1];
        preview.extend_from_slice(&[0xe4, 0xb8, b'\n']);
        let key = "line\nquote'; $marker *";
        let mut replies = [
            (
                "--raw TYPE 'line\nquote'\\''; $marker *'",
                b"string\n".to_vec(),
            ),
            ("--raw TTL 'line\nquote'\\''; $marker *'", b"23\n".to_vec()),
            (
                "--raw GETRANGE 'line\nquote'\\''; $marker *' 0 4096",
                preview,
            ),
        ]
        .into_iter();
        let detail = inspect_key(key, None, |args, limit| {
            let (expected, output) = replies.next().expect("unexpected Redis command");
            assert_eq!(args, expected);
            assert!(output.len() <= limit);
            Ok(output)
        })
        .unwrap();
        assert_eq!(detail.key_type, "string");
        assert_eq!(detail.ttl_seconds, 23);
        assert_eq!(detail.value.unwrap(), "x".repeat(VALUE_LIMIT - 1));
        assert!(detail.truncated);
        assert!(replies.next().is_none());
    }

    #[test]
    fn inspect_distinguishes_empty_string_permanent_collections_and_expiration() {
        for (replies, expected_type, ttl, value) in [
            (
                vec![b"string\n".as_slice(), b"-1\n", b"\n"],
                "string",
                -1,
                Some(""),
            ),
            (
                vec![b"string\n".as_slice(), b"0\n", b"line\n\n"],
                "string",
                0,
                Some("line\n"),
            ),
            (vec![b"hash\n".as_slice(), b"-1\n"], "hash", -1, None),
            (vec![b"list\n".as_slice(), b"4\n"], "list", 4, None),
            (vec![b"none\n".as_slice()], "none", -2, None),
            (vec![b"set\n".as_slice(), b"-2\n"], "none", -2, None),
            (
                vec![b"string\n".as_slice(), b"8\n", b"\xff\n"],
                "string",
                8,
                None,
            ),
        ] {
            let mut replies = replies.into_iter();
            let detail =
                inspect_key("", None, |_, _| Ok(replies.next().unwrap().to_vec())).unwrap();
            assert_eq!(detail.key_type, expected_type);
            assert_eq!(detail.ttl_seconds, ttl);
            assert_eq!(detail.value.as_deref(), value);
            assert!(!detail.truncated);
            assert!(replies.next().is_none());
        }
    }

    #[test]
    fn inspect_redacts_preview_and_enforces_the_post_redaction_budget() {
        let mut replies = [
            b"string\n".to_vec(),
            b"-1\n".to_vec(),
            [vec![b'x'; VALUE_LIMIT], vec![b'\n']].concat(),
        ]
        .into_iter();
        let detail = inspect_key("fixture", Some("x"), |_, _| Ok(replies.next().unwrap())).unwrap();
        let text = detail.value.unwrap();
        assert!(text.starts_with("[REDACTED]"));
        assert!(!text.contains('x'));
        assert_eq!(text.len(), VALUE_LIMIT);
        assert!(detail.truncated);
    }

    #[test]
    fn transport_budget_rejects_extra_bytes_and_expires_despite_progress() {
        let mut limit = ReadLimit::new(12);
        limit.accept(10).unwrap();
        limit.accept(2).unwrap();
        assert!(limit.accept(1).is_err());
        limit.started -= Duration::from_secs(5);
        assert!(limit.expired());
    }
}
