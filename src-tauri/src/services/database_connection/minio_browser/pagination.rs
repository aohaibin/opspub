use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use uuid::Uuid;

use super::{invalid, unavailable, MinioObject, MinioObjectPage};
use crate::error::AppError;
use crate::models::DatabaseConnection;

const SESSION_TTL: Duration = Duration::from_secs(300);
const MAX_SESSIONS: usize = 16;
const MAX_PAGES: u16 = 50;
const MAX_OBJECTS: u16 = 1_000;

#[derive(Default)]
pub struct MinioBrowses(Mutex<HashMap<String, Browse>>);

#[derive(PartialEq, Eq)]
struct Scope {
    connection_id: i64,
    updated_at: String,
    endpoint: (i64, String, i32, bool, String),
    identity: (String, String, String, String),
    bucket: String,
    prefix: String,
    limit: u16,
}

impl Scope {
    fn new(connection: &DatabaseConnection, bucket: &str, prefix: &str, limit: u16) -> Self {
        Self {
            connection_id: connection.id,
            updated_at: connection.updated_at.clone(),
            endpoint: (
                connection.server_id,
                connection.host.clone(),
                connection.port,
                connection.ssh_tunnel,
                connection.tls_config.clone(),
            ),
            identity: (
                connection.username.clone(),
                connection.namespace.clone(),
                connection.database_name.clone(),
                connection.credentials_ref.clone(),
            ),
            bucket: bucket.into(),
            prefix: prefix.into(),
            limit,
        }
    }
}

struct Browse {
    expires: Instant,
    scope: Scope,
    generation: Uuid,
    cursor: Option<Uuid>,
    upstream: Option<String>,
    seen: HashSet<String>,
    in_flight: bool,
    pages: u16,
    objects: u16,
}

fn stale() -> AppError {
    invalid("MinIO 分页游标无效或已过期，请刷新对象列表")
}

impl MinioBrowses {
    pub(super) fn page(
        &self,
        owner: &str,
        connection: &DatabaseConnection,
        bucket: &str,
        prefix: &str,
        limit: u16,
        cursor: Option<Uuid>,
        fetch: impl FnOnce(Option<&str>, u16) -> Result<(Vec<MinioObject>, Option<String>), AppError>,
    ) -> Result<MinioObjectPage, AppError> {
        let scope = Scope::new(connection, bucket, prefix, limit);
        let (generation, upstream, request_limit) = {
            let mut active = self.0.lock().map_err(|_| stale())?;
            let now = Instant::now();
            active.retain(|_, entry| entry.expires > now);
            if cursor.is_none() {
                if active.len() >= MAX_SESSIONS && !active.contains_key(owner) {
                    return Err(unavailable("MinIO 活跃浏览会话过多，请稍后重试"));
                }
                active.insert(
                    owner.into(),
                    Browse {
                        expires: now + SESSION_TTL,
                        scope,
                        generation: Uuid::new_v4(),
                        cursor: None,
                        upstream: None,
                        seen: HashSet::new(),
                        in_flight: true,
                        pages: 0,
                        objects: 0,
                    },
                );
            } else {
                let entry = active.get_mut(owner).ok_or_else(stale)?;
                if entry.scope != scope || entry.cursor != cursor || entry.in_flight {
                    return Err(stale());
                }
                entry.in_flight = true;
            }
            let entry = active.get(owner).ok_or_else(stale)?;
            (
                entry.generation,
                entry.upstream.clone(),
                limit.min(MAX_OBJECTS - entry.objects),
            )
        };

        // 网络请求期间释放锁，刷新可替换这一代，旧响应不能提交到新会话。
        let response = fetch(upstream.as_deref(), request_limit);
        let mut active = self.0.lock().map_err(|_| stale())?;
        let entry = active
            .get_mut(owner)
            .filter(|entry| entry.generation == generation && entry.expires > Instant::now())
            .ok_or_else(stale)?;
        entry.in_flight = false;
        let (items, next) = response?;
        let count = u16::try_from(items.len())
            .ok()
            .filter(|count| *count <= request_limit)
            .ok_or_else(|| unavailable("MinIO 对象列表超过单页条目上限"))?;
        entry.pages += 1;
        entry.objects += count;
        let repeated = next
            .as_ref()
            .is_some_and(|token| !entry.seen.insert(token.clone()));
        let truncated = next.is_some()
            && (entry.pages >= MAX_PAGES || entry.objects >= MAX_OBJECTS || repeated);
        let next_cursor = if let Some(next) = next.filter(|_| !truncated) {
            let token = Uuid::new_v4();
            entry.upstream = Some(next);
            entry.cursor = Some(token);
            Some(token)
        } else {
            active.remove(owner);
            None
        };
        Ok(MinioObjectPage {
            bucket: bucket.into(),
            items,
            next_cursor,
            truncated,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::database_connection::minio_browser::tests::connection;

    fn next(token: &str) -> (Vec<MinioObject>, Option<String>) {
        (vec![], Some(token.into()))
    }

    #[test]
    fn cursor_is_bound_to_owner_connection_bucket_prefix_limit_and_generation() {
        let browses = MinioBrowses::default();
        let record = connection(1234);
        let mut other = record.clone();
        other.id += 1;
        let mut changed = record.clone();
        changed.credentials_ref.push_str("-rotated");
        let first = || {
            browses.page("window", &record, "bucket", "prefix", 10, None, |_, _| {
                Ok(next("a"))
            })
        };
        let old = first().unwrap().next_cursor;
        for (owner, record, bucket, prefix, limit) in [
            ("other", &record, "bucket", "prefix", 10),
            ("window", &other, "bucket", "prefix", 10),
            ("window", &changed, "bucket", "prefix", 10),
            ("window", &record, "another", "prefix", 10),
            ("window", &record, "bucket", "other", 10),
            ("window", &record, "bucket", "prefix", 11),
        ] {
            assert!(browses
                .page(owner, record, bucket, prefix, limit, old, |_, _| panic!(
                    "out-of-scope cursor called upstream"
                ))
                .is_err());
        }
        let latest = first().unwrap().next_cursor;
        let resume = |cursor| {
            browses.page(
                "window",
                &record,
                "bucket",
                "prefix",
                10,
                cursor,
                |token, _| {
                    assert_eq!(token, Some("a"));
                    Ok((vec![], None))
                },
            )
        };
        assert!(resume(old).is_err());
        let done = resume(latest).unwrap();
        assert!(done.next_cursor.is_none() && !done.truncated);
        assert!(resume(latest).is_err());

        let expired = first().unwrap().next_cursor;
        browses.0.lock().unwrap().get_mut("window").unwrap().expires = Instant::now();
        assert!(resume(expired).is_err());
    }

    #[test]
    fn pagination_stops_at_total_object_budget_and_resets_explicitly() {
        let browses = MinioBrowses::default();
        let connection = connection(1234);
        let mut token = None;
        let mut count = 0;
        for i in 0..11 {
            let page = browses
                .page(
                    "window",
                    &connection,
                    "bucket",
                    "",
                    99,
                    token,
                    |_, limit| {
                        assert_eq!(limit, if i == 10 { 10 } else { 99 });
                        let object = MinioObject {
                            key: "fixture".into(),
                            last_modified: None,
                            etag: None,
                            size: 0,
                        };
                        Ok((vec![object; limit.into()], Some(i.to_string())))
                    },
                )
                .unwrap();
            count += page.items.len();
            assert_eq!(page.truncated, i == 10);
            if i == 10 {
                assert!(page.next_cursor.is_none());
                assert!(browses
                    .page(
                        "window",
                        &connection,
                        "bucket",
                        "",
                        99,
                        token,
                        |_, _| panic!("closed session reused")
                    )
                    .is_err());
            }
            token = page.next_cursor;
        }
        assert_eq!(count, usize::from(MAX_OBJECTS));
        let reset = browses
            .page(
                "window",
                &connection,
                "bucket",
                "",
                99,
                None,
                |token, limit| {
                    assert!(token.is_none());
                    assert_eq!(limit, 99);
                    Ok(next("reset"))
                },
            )
            .unwrap();
        assert!(reset.next_cursor.is_some() && !reset.truncated);
    }

    #[test]
    fn empty_pages_and_token_cycles_cannot_bypass_page_budget() {
        let browses = MinioBrowses::default();
        let connection = connection(1234);
        let mut token = None;
        for i in 0..MAX_PAGES {
            let page = browses
                .page("window", &connection, "bucket", "", 1, token, |_, _| {
                    Ok(next(&i.to_string()))
                })
                .unwrap();
            token = page.next_cursor;
            assert_eq!(page.truncated, i + 1 == MAX_PAGES);
        }
        assert!(token.is_none());
        for upstream in ["a", "b", "a"] {
            let page = browses
                .page("window", &connection, "bucket", "", 1, token, |_, _| {
                    Ok(next(upstream))
                })
                .unwrap();
            token = page.next_cursor;
        }
        assert!(token.is_none());
    }
}
