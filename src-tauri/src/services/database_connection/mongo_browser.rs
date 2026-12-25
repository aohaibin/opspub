use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::AppError;

const DEFAULT_PAGE_SIZE: u32 = 25;
const MAX_PAGE_SIZE: u32 = 50;
const CATALOG_LIMIT: u32 = 500;
const DOCUMENT_LIMIT: u32 = 5_000;
const QUERY_TIMEOUT_MS: u32 = 4_000;
pub(super) const OUTPUT_LIMIT: usize = 1024 * 1024;
const FRAME: &str = "REEVE_MONGO_BROWSE:";

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, tag = "kind", rename_all = "camelCase")]
pub enum MongoBrowseTarget {
    Databases,
    Collections {
        database: String,
    },
    Documents {
        database: String,
        collection: String,
    },
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MongoBrowsePage {
    pub items: Vec<Value>,
    pub next_cursor: Option<u32>,
    pub limit_reached: bool,
    pub truncated: bool,
    pub export_token: Option<uuid::Uuid>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WirePage {
    items: Vec<Value>,
    has_more: bool,
    #[serde(default)]
    too_large: bool,
    #[serde(default)]
    truncated: bool,
}

pub(super) fn output_too_large() -> AppError {
    AppError::ResourceUnsupported("MongoDB 返回超过 1 MiB 浏览上限。".into())
}

fn invalid_response() -> AppError {
    AppError::ResourceUnsupported("MongoDB 浏览返回格式无效。请检查远端 mongosh 版本。".into())
}

fn validate_name(name: &str, max_bytes: usize) -> Result<(), AppError> {
    if name.is_empty() || name.len() > max_bytes || name.contains('\0') {
        return Err(AppError::InvalidInput(
            "MongoDB 数据库或集合名称无效".into(),
        ));
    }
    Ok(())
}

fn database_expression(database: Option<&str>) -> Result<String, AppError> {
    let Some(database) = database else {
        return Ok("db".into());
    };
    validate_name(database, 63)?;
    Ok(format!(
        "db.getSiblingDB({})",
        serde_json::to_string(database)?
    ))
}

fn print_catalog(offset: u32, count: u32) -> String {
    format!(
        "const items = names.slice({offset}, {offset} + {count});\n\
         print('\\n{FRAME}' + JSON.stringify({{items, hasMore: names.length > {offset} + {count} || more}}));"
    )
}

fn database_list(offset: u32, count: u32) -> String {
    // listDatabases 返回一份 BSON 命令响应，不提供服务端游标。
    format!(
        "const result = await db.getSiblingDB('admin').runCommand({{listDatabases: 1, nameOnly: true, authorizedDatabases: true, maxTimeMS: {QUERY_TIMEOUT_MS}}});\n\
         if (result.ok !== 1) throw new Error('listDatabases failed');\n\
         const databases = result.databases;\n\
         const more = databases.length > {CATALOG_LIMIT};\n\
         databases.sort((left, right) => left.name < right.name ? -1 : left.name > right.name ? 1 : 0);\n\
         const names = databases.slice(0, {CATALOG_LIMIT}).map(item => item.name);\n{}",
        print_catalog(offset, count)
    )
}

fn collection_list(database: Option<&str>, offset: u32, count: u32) -> Result<String, AppError> {
    let database = database_expression(database)?;
    let batch_size = CATALOG_LIMIT + 1;
    Ok(format!(
        "const target = {database};\n\
         const result = await target.runCommand({{listCollections: 1, nameOnly: true, authorizedCollections: true, cursor: {{batchSize: {batch_size}}}, maxTimeMS: {QUERY_TIMEOUT_MS}}});\n\
         if (result.ok !== 1) throw new Error('listCollections failed');\n\
         const cursor = result.cursor;\n\
         const more = cursor.id.toString() !== '0';\n\
         if (more) await target.runCommand({{killCursors: '$cmd.listCollections', cursors: [cursor.id], maxTimeMS: {QUERY_TIMEOUT_MS}}});\n\
         const names = cursor.firstBatch.map(item => item.name).sort();\n{}",
        print_catalog(offset, count)
    ))
}

fn document_list(
    database: Option<&str>,
    collection: &str,
    offset: u32,
    count: u32,
    legacy: bool,
) -> Result<String, AppError> {
    validate_name(collection, 255)?;
    let database = database_expression(database)?;
    let collection = serde_json::to_string(collection)?;
    let read_limit = count + u32::from(!legacy);
    let order = if legacy {
        ""
    } else {
        ".sort({_id: 1}).collation({locale: 'simple'})"
    };
    let serialize = if legacy {
        "JSON.stringify(doc)"
    } else {
        "EJSON.stringify(doc, null, 0, {relaxed: false})"
    };
    let lookahead = if legacy {
        String::new()
    } else {
        format!("if (items.length === {count}) hasMore = await cursor.hasNext();")
    };
    let print_result = if legacy {
        format!("print('\\n{FRAME}' + '{{\"items\":[' + items.join(',') + '],\"hasMore\":false,\"tooLarge\":' + hasMore + '}}');")
    } else {
        format!("print('\\n{FRAME}' + '{{\"items\":[' + items.join(',') + '],\"hasMore\":' + hasMore + ',\"truncated\":' + truncated + '}}');")
    };
    let oversized = if legacy {
        "hasMore = true; break;"
    } else {
        "truncated = true;\n\
         if (items.length > 0) { hasMore = true; break; }\n\
         items.push(project(doc, remaining - 3));\n\
         hasMore = await cursor.hasNext();\n\
         break;"
    };
    // 每次只取一个文档，累计 JSON 体积达到预算时停止，后续从已消费的偏移继续。
    let text_budget = OUTPUT_LIMIT - 256;
    Ok(format!(
        "const cursor = {database}.getCollection({collection}).find({{}}){order}.skip({offset}).limit({read_limit}).batchSize(1).maxTimeMS({QUERY_TIMEOUT_MS});\n\
         const items = [];\n\
         let remaining = {text_budget};\n\
         let hasMore = false;\n\
         let truncated = false;\n\
         function utf8Length(text) {{\n\
           let bytes = 0;\n\
           for (const character of text) {{\n\
             const code = character.codePointAt(0);\n\
             bytes += code < 0x80 ? 1 : code < 0x800 ? 2 : code < 0x10000 ? 3 : 4;\n\
           }}\n\
           return bytes;\n\
         }}\n\
         function project(doc, budget) {{\n\
           const fields = [];\n\
           for (const key in doc) {{\n\
             if (!Object.prototype.hasOwnProperty.call(doc, key)) continue;\n\
             const field = EJSON.stringify({{[key]: doc[key]}}, null, 0, {{relaxed: false}}).slice(1, -1);\n\
             const bytes = utf8Length(field) + 1;\n\
             if (bytes > budget) continue;\n\
             budget -= bytes;\n\
             fields.push(field);\n\
           }}\n\
           return '{{' + fields.join(',') + '}}';\n\
         }}\n\
         try {{\n\
           while (items.length < {count} && (await cursor.hasNext())) {{\n\
             const doc = await cursor.next();\n\
             const text = {serialize};\n\
             const bytes = utf8Length(text) + 1;\n\
             if (bytes > remaining) {{ {oversized} }}\n\
             remaining -= bytes;\n\
             items.push(text);\n\
           }}\n\
           {lookahead}\n\
         }} finally {{ await cursor.close(); }}\n{print_result}"
    ))
}

fn decode(output: &str, max_items: u32) -> Result<WirePage, AppError> {
    if output.len() > OUTPUT_LIMIT {
        return Err(output_too_large());
    }
    let mut frames = output.lines().filter_map(|line| line.strip_prefix(FRAME));
    let line = frames.next().ok_or_else(invalid_response)?;
    if frames.next().is_some() {
        return Err(invalid_response());
    }
    let page: WirePage = serde_json::from_str(line).map_err(|_| invalid_response())?;
    if page.too_large {
        return Err(output_too_large());
    }
    if page.items.len() > max_items as usize || (page.items.is_empty() && page.has_more) {
        return Err(invalid_response());
    }
    Ok(page)
}

fn contains_password(value: &Value, password: &str) -> bool {
    match value {
        Value::String(text) => text.contains(password),
        Value::Number(number) => number.to_string().contains(password),
        Value::Array(items) => items.iter().any(|item| contains_password(item, password)),
        Value::Object(fields) => fields
            .iter()
            .any(|(key, item)| key.contains(password) || contains_password(item, password)),
        _ => false,
    }
}

fn redact_value(value: &mut Value, password: &str) -> bool {
    use serde_json::json;

    match value {
        Value::String(text) if text.contains(password) => {
            // Unrestricted strings can use a visible marker. Avoid leaving the secret in the marker.
            *text = if "[REDACTED]".contains(password) {
                ""
            } else {
                "[REDACTED]"
            }
            .into();
        }
        Value::Array(items) => items.retain_mut(|item| redact_value(item, password)),
        Value::Object(fields) => {
            if fields.keys().all(|key| key.starts_with('$')) {
                // BSON wrappers are atomic. Redact with valid values of the same type.
                let replacement = match fields
                    .keys()
                    .map(String::as_str)
                    .collect::<Vec<_>>()
                    .as_slice()
                {
                    [tag @ ("$numberInt" | "$numberLong" | "$numberDecimal")] => {
                        Some(json!({(*tag): "0"}))
                    }
                    ["$numberDouble"] => Some(json!({"$numberDouble": "0.0"})),
                    ["$oid"] => Some(json!({"$oid": "000000000000000000000000"})),
                    ["$date"] => Some(json!({"$date": {"$numberLong": "0"}})),
                    ["$binary"] => Some(json!({"$binary": {"base64": "", "subType": "00"}})),
                    ["$regularExpression"] => {
                        Some(json!({"$regularExpression": {"pattern": "", "options": ""}}))
                    }
                    ["$symbol"] => Some(json!({"$symbol": ""})),
                    ["$code"] => Some(json!({"$code": ""})),
                    ["$code", "$scope"] | ["$scope", "$code"] => {
                        Some(json!({"$code": "", "$scope": {}}))
                    }
                    ["$timestamp"] => Some(json!({"$timestamp": {"t": 0, "i": 0}})),
                    ["$dbPointer"] => Some(
                        json!({"$dbPointer": {"$ref": "", "$id": {"$oid": "000000000000000000000000"}}}),
                    ),
                    _ => None,
                };
                if let Some(replacement) = replacement {
                    if contains_password(value, password) {
                        if contains_password(&replacement, password) {
                            return false;
                        }
                        *value = replacement;
                    }
                    return true;
                }
            }
            fields.retain(|key, item| !key.contains(password) && redact_value(item, password));
        }
        _ => {}
    }
    true
}

fn sanitize_documents(items: &mut [Value], password: Option<&str>) -> Result<(), AppError> {
    for item in items {
        if !item.is_object() {
            return Err(invalid_response());
        }
        if let Some(password) = password.filter(|value| !value.is_empty()) {
            // Each entry is a collection document, even when its root keys resemble EJSON tags.
            if let Some(fields) = item.as_object_mut() {
                fields
                    .retain(|key, value| !key.contains(password) && redact_value(value, password));
            }
        }
    }
    Ok(())
}

fn sanitize_names(items: &mut Vec<Value>, password: Option<&str>) -> Result<(), AppError> {
    if items.iter().any(|item| {
        !item
            .as_str()
            .is_some_and(|name| !name.is_empty() && name.len() <= 255 && !name.contains('\0'))
    }) {
        return Err(invalid_response());
    }
    if let Some(password) = password.filter(|value| !value.is_empty()) {
        // 脱敏后的名称不能作为查询目标，因此省略该项并保留原始分页边界。
        items.retain(|item| !item.as_str().is_some_and(|name| name.contains(password)));
    }
    Ok(())
}

pub(super) fn browse(
    target: MongoBrowseTarget,
    limit: Option<u32>,
    cursor: Option<u32>,
    password: Option<&str>,
    run: impl FnOnce(&str) -> Result<String, AppError>,
) -> Result<MongoBrowsePage, AppError> {
    let limit = limit.unwrap_or(DEFAULT_PAGE_SIZE);
    let offset = cursor.unwrap_or(0);
    let documents = matches!(target, MongoBrowseTarget::Documents { .. });
    let budget = if documents {
        DOCUMENT_LIMIT
    } else {
        CATALOG_LIMIT
    };
    if !(1..=MAX_PAGE_SIZE).contains(&limit) || offset >= budget {
        return Err(AppError::InvalidInput("MongoDB 分页参数超出范围".into()));
    }
    let count = limit.min(budget - offset);
    let expression = match target {
        MongoBrowseTarget::Databases => database_list(offset, count),
        MongoBrowseTarget::Collections { database } => {
            collection_list(Some(&database), offset, count)?
        }
        MongoBrowseTarget::Documents {
            database,
            collection,
        } => document_list(Some(&database), &collection, offset, count, false)?,
    };
    let mut page = decode(&run(&expression)?, count)?;
    if documents {
        sanitize_documents(&mut page.items, password)?;
        bounded_document_page(page, offset, budget)
    } else {
        let consumed = offset + page.items.len() as u32;
        sanitize_names(&mut page.items, password)?;
        Ok(MongoBrowsePage {
            items: page.items,
            next_cursor: (page.has_more && consumed < budget).then_some(consumed),
            limit_reached: page.has_more && consumed == budget,
            truncated: page.truncated,
            export_token: None,
        })
    }
}

fn bounded_document_page(
    wire: WirePage,
    offset: u32,
    budget: u32,
) -> Result<MongoBrowsePage, AppError> {
    let mut page = MongoBrowsePage {
        items: Vec::with_capacity(wire.items.len()),
        next_cursor: Some(budget),
        limit_reached: false,
        truncated: false,
        export_token: Some(uuid::Uuid::nil()),
    };
    // Reserve the largest serialized envelope, including the optional export UUID.
    let mut remaining = OUTPUT_LIMIT - serde_json::to_vec(&page)?.len();
    page.export_token = None;
    page.truncated = wire.truncated;
    let mut more = wire.has_more;
    let total = wire.items.len();
    for document in wire.items {
        let size = serde_json::to_vec(&document)?.len() + usize::from(!page.items.is_empty());
        if size <= remaining {
            remaining -= size;
            page.items.push(document);
        } else if page.items.is_empty() {
            // Keep whole fields to preserve nested Canonical Extended JSON values.
            page.items.push(project_document(document, remaining)?);
            page.truncated = true;
            more |= total > 1;
            break;
        } else {
            page.truncated = true;
            more = true;
            break;
        }
    }
    let end = offset + page.items.len() as u32;
    page.next_cursor = (more && end < budget).then_some(end);
    page.limit_reached = more && end == budget;
    Ok(page)
}

fn project_document(document: Value, mut budget: usize) -> Result<Value, AppError> {
    let Value::Object(fields) = document else {
        return Err(invalid_response());
    };
    let mut projected = serde_json::Map::new();
    budget -= 2; // Object braces.
    for (key, value) in fields {
        let size = serde_json::to_vec(&key)?.len()
            + serde_json::to_vec(&value)?.len()
            + 1
            + usize::from(!projected.is_empty());
        if size <= budget {
            budget -= size;
            projected.insert(key, value);
        }
    }
    Ok(Value::Object(projected))
}

pub(super) fn check_ipc_response(page: &MongoBrowsePage) -> Result<(), AppError> {
    if serde_json::to_vec(page)?.len() > OUTPUT_LIMIT {
        return Err(output_too_large());
    }
    Ok(())
}

pub(super) fn legacy_collections(
    password: Option<&str>,
    run: impl FnOnce(&str) -> Result<String, AppError>,
) -> Result<Vec<crate::models::MongoCollectionItem>, AppError> {
    let expression = collection_list(None, 0, CATALOG_LIMIT)?;
    let mut page = decode(&run(&expression)?, CATALOG_LIMIT)?;
    if page.has_more {
        return Err(AppError::ResourceUnsupported(
            "MongoDB 集合数超过 500，请使用分页浏览。".into(),
        ));
    }
    sanitize_names(&mut page.items, password)?;
    Ok(page
        .items
        .into_iter()
        .filter_map(|item| {
            let name = item.as_str()?.trim();
            (!name.is_empty()).then(|| crate::models::MongoCollectionItem {
                name: name.into(),
                document_count: None,
            })
        })
        .collect())
}

pub(super) fn legacy_documents(
    collection: &str,
    limit: u32,
    password: Option<&str>,
    run: impl FnOnce(&str) -> Result<String, AppError>,
) -> Result<String, AppError> {
    if !collection
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || "_.$-".contains(ch))
    {
        return Err(AppError::InvalidInput(
            "MongoDB 集合名称包含非法字符".into(),
        ));
    }
    let count = limit.clamp(1, 500);
    let expression = document_list(None, collection, 0, count, true)?;
    let mut page = decode(&run(&expression)?, count)?;
    sanitize_documents(&mut page.items, password)?;
    let response = serde_json::to_string(&page.items)?;
    if serde_json::to_vec(&response)?.len() > OUTPUT_LIMIT {
        return Err(output_too_large());
    }
    Ok(response)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::process::Command;

    fn reply(items: Value, has_more: bool) -> String {
        format!("{FRAME}{}\n", json!({"items": items, "hasMore": has_more}))
    }

    fn documents() -> MongoBrowseTarget {
        MongoBrowseTarget::Documents {
            database: "fixture".into(),
            collection: "fixture".into(),
        }
    }

    #[test]
    fn mongo_browser_full_ipc_budget_includes_escaped_keys_utf8_and_token() {
        let large_key = format!("{}{}", "\u{1}".repeat(125_000), "数".repeat(100_000));
        let mut doc =
            json!({ (large_key.clone()): "", "stable": {"$numberLong": "9007199254740993"} });
        for i in 0..4_000 {
            doc.as_object_mut()
                .unwrap()
                .insert(format!("field-{i}"), Value::String("x".into()));
        }
        // A compact frame that fits before redaction grows beyond even the whole reply budget.
        let small_key = "数".repeat(317_000);
        let mut second = doc.as_object().unwrap().clone();
        second.remove(&large_key);
        second.insert(small_key, Value::Null);
        let frame = reply(json!([{}, second]), false);
        assert!(frame.len() < OUTPUT_LIMIT);
        let mut result = browse(documents(), Some(2), Some(17), Some("x"), |_| Ok(frame)).unwrap();
        assert_eq!(result.items, vec![json!({})]);
        assert_eq!(result.next_cursor, Some(18));
        assert!(result.truncated);
        result.export_token = Some(uuid::Uuid::new_v4());
        check_ipc_response(&result).unwrap();

        // A first document larger than one reply still consumes exactly one cursor position.
        let mut result = bounded_document_page(
            WirePage {
                items: vec![doc, json!({})],
                has_more: false,
                too_large: false,
                truncated: false,
            },
            18,
            DOCUMENT_LIMIT,
        )
        .unwrap();
        result.export_token = Some(uuid::Uuid::new_v4());
        assert!(serde_json::to_vec(&result).unwrap().len() <= OUTPUT_LIMIT);
        assert!(result.items[0].get(&large_key).is_none());
        assert_eq!(
            result.items[0]["stable"],
            json!({"$numberLong": "9007199254740993"})
        );
        assert!(result.truncated);
        assert_eq!(result.next_cursor, Some(19));
    }

    #[test]
    fn mongo_browser_redacts_ejson_payloads_without_corrupting_wrapper_types() {
        let secret = "1234";
        let source = json!({
            "long": {"$numberLong": "912345"},
            "date": {"$date": {"$numberLong": "912345"}},
            "decimal": {"$numberDecimal": "1234.00"},
            "binary": {"$binary": {"base64": "1234", "subType": "00"}},
            "oid": {"$oid": "000000000000000000001234"},
            "regex": {"$regularExpression": {"pattern": "a1234", "options": "i"}},
            "script": {"$code": "1234", "$scope": {"text": "unchanged"}},
            "clock": {"$timestamp": {"t": 912345, "i": 9}},
            "increment": {"$timestamp": {"t": 9, "i": 1234}},
            "unaffected": {"$timestamp": {"t": 4294967295u32, "i": 8}},
            "nested": ["1234", {"$numberLong": "9007199254740993"}],
        });
        let result = browse(documents(), None, None, Some(secret), |_| {
            Ok(reply(json!([source]), false))
        })
        .unwrap();
        let doc = &result.items[0];
        assert_eq!(doc["long"], json!({"$numberLong": "0"}));
        assert_eq!(doc["date"], json!({"$date": {"$numberLong": "0"}}));
        assert_eq!(doc["decimal"], json!({"$numberDecimal": "0"}));
        assert_eq!(
            doc["binary"],
            json!({"$binary": {"base64": "", "subType": "00"}})
        );
        assert_eq!(doc["oid"], json!({"$oid": "000000000000000000000000"}));
        assert_eq!(
            doc["regex"],
            json!({"$regularExpression": {"pattern": "", "options": ""}})
        );
        assert_eq!(doc["script"], json!({"$code": "", "$scope": {}}));
        assert_eq!(doc["clock"], json!({"$timestamp": {"t": 0, "i": 0}}));
        assert_eq!(doc["increment"], doc["clock"]);
        assert_eq!(
            doc["unaffected"],
            json!({"$timestamp": {"t": 4294967295u32, "i": 8}})
        );
        assert_eq!(
            doc["nested"],
            json!(["[REDACTED]", {"$numberLong": "9007199254740993"}])
        );
        assert!(!doc.to_string().contains(secret));
    }

    #[test]
    fn mongo_browser_accepts_exact_response_limit_and_reports_catalog_and_document_caps() {
        let mut page = MongoBrowsePage {
            items: vec![json!({"value": ""})],
            next_cursor: Some(4999),
            limit_reached: false,
            truncated: false,
            export_token: Some(uuid::Uuid::nil()),
        };
        let overhead = serde_json::to_vec(&page).unwrap().len();
        page.items[0]["value"] = Value::String("a".repeat(OUTPUT_LIMIT - overhead));
        assert_eq!(serde_json::to_vec(&page).unwrap().len(), OUTPUT_LIMIT);
        check_ipc_response(&page).unwrap();
        page.items[0]["value"] = Value::String("a".repeat(OUTPUT_LIMIT - overhead + 1));
        assert!(check_ipc_response(&page).is_err());

        let end = browse(documents(), Some(50), Some(4999), None, |code| {
            assert!(code.contains(".skip(4999).limit(2)"));
            Ok(reply(json!([{}]), true))
        })
        .unwrap();
        assert_eq!(end.next_cursor, None);
        assert!(end.limit_reached);
    }

    fn run_fake_mongosh(prelude: &str, expression: &str) -> Result<String, AppError> {
        let output = Command::new("node")
            .args([
                "--input-type=module",
                "--eval",
                &format!("{prelude}\n{expression}"),
            ])
            .output()
            .expect("run Node fixture");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(String::from_utf8(output.stdout).expect("UTF-8 fixture"))
    }

    #[test]
    fn mongo_browser_catalog_pagination_and_caps() {
        let first = browse(MongoBrowseTarget::Databases, Some(2), None, None, |code| {
            assert!(code.contains("listDatabases: 1, nameOnly: true, authorizedDatabases: true"));
            Ok(reply(json!(["fixture_admin", "fixture_orders"]), true))
        })
        .unwrap();
        assert_eq!(first.items, vec!["fixture_admin", "fixture_orders"]);
        assert_eq!(first.next_cursor, Some(2));
        assert!(!first.limit_reached);

        let last = browse(
            MongoBrowseTarget::Collections {
                database: "fixture_orders".into(),
            },
            Some(25),
            Some(499),
            None,
            |code| {
                assert!(code.contains("db.getSiblingDB(\"fixture_orders\")"));
                assert!(code
                    .contains("listCollections: 1, nameOnly: true, authorizedCollections: true"));
                assert!(code.contains("batchSize: 501"));
                assert!(code.contains("names.slice(499, 499 + 1)"));
                assert!(!code.contains("getMore"));
                Ok(reply(json!(["fixture_items"]), true))
            },
        )
        .unwrap();
        assert_eq!(last.next_cursor, None);
        assert!(last.limit_reached);
    }

    #[test]
    fn mongo_browser_documents_support_special_names_and_bson_values() {
        let collection = "fixture\"; dropDatabase(); // '$`\n";
        let document = json!({"_id": {"$oid": "000000000000000000000001"}, "count": {"$numberLong": "9007199254740993"}, "lines": [1, {"ok": true}]});
        let page = browse(MongoBrowseTarget::Documents {
            database: "fixture".into(), collection: collection.into(),
        }, Some(25), Some(12), None, |code| {
            assert!(code.contains(&format!(".getCollection({}).find({{}})", serde_json::to_string(collection).unwrap())));
            assert!(code.contains(".sort({_id: 1}).collation({locale: 'simple'}).skip(12).limit(26).batchSize(1).maxTimeMS(4000)"));
            assert!(code.contains("EJSON.stringify(doc, null, 0, {relaxed: false})"));
                assert!(code.contains("finally { await cursor.close(); }"));
            assert!(!code.contains(".toArray()"));
            Ok(reply(json!([document]), true))
        }).unwrap();
        // 达到字节预算时页长可缩短，游标按实际返回条数推进。
        assert_eq!(page.items, vec![document]);
        assert_eq!(page.next_cursor, Some(13));
    }

    #[test]
    fn mongo_browser_rejects_invalid_scope_and_pagination_before_transport() {
        for (limit, cursor) in [
            (Some(0), None),
            (Some(51), None),
            (None, Some(500)),
            (None, Some(u32::MAX)),
        ] {
            assert!(browse(
                MongoBrowseTarget::Databases,
                limit,
                cursor,
                None,
                |_| panic!("invalid pagination reached transport")
            )
            .is_err());
        }
        for (database, collection, cursor) in [
            ("", "fixture", None),
            ("fixture", "bad\0name", None),
            ("fixture", "fixture", Some(5_000)),
        ] {
            assert!(browse(
                MongoBrowseTarget::Documents {
                    database: database.into(),
                    collection: collection.into()
                },
                None,
                cursor,
                None,
                |_| panic!("invalid target reached transport")
            )
            .is_err());
        }
        assert!(
            serde_json::from_value::<MongoBrowseTarget>(json!({"kind": "dropDatabase"})).is_err()
        );
        assert!(
            serde_json::from_value::<MongoBrowseTarget>(json!({"kind": "deleteMany"})).is_err()
        );
        assert!(serde_json::from_value::<MongoBrowseTarget>(json!({
            "kind": "documents", "database": "fixture", "collection": "items", "filter": {}
        }))
        .is_err());
    }

    #[test]
    fn mongo_browser_rejects_invalid_or_over_budget_responses() {
        let over_limit = "x".repeat(OUTPUT_LIMIT + 1);
        for output in [
            "unframed diagnostic".into(),
            over_limit,
            reply(json!(["one", "two"]), false),
            reply(json!([]), true),
            reply(json!([{"name": "not a string"}]), false),
            format!("{FRAME}{{\"items\":[],\"hasMore\":true,\"tooLarge\":true}}"),
            format!(
                "{}{}",
                reply(json!(["one"]), false),
                reply(json!(["two"]), false)
            ),
        ] {
            assert!(
                browse(MongoBrowseTarget::Databases, Some(1), None, None, |_| Ok(
                    output
                ))
                .is_err()
            );
        }
    }

    #[test]
    fn mongo_browser_redacts_parsed_values_and_omits_sensitive_names() {
        let secret = "fixture\\\"secret";
        let page = browse(
            MongoBrowseTarget::Documents {
                database: "fixture".into(),
                collection: "items".into(),
            },
            None,
            None,
            Some(secret),
            |_| {
                Ok(reply(
                    json!([{(secret): 1, "nested": [{"value": format!("prefix {secret}")}]}]),
                    false,
                ))
            },
        )
        .unwrap();
        assert_eq!(
            page.items,
            vec![json!({"nested": [{"value": "[REDACTED]"}]})]
        );

        let page = browse(
            MongoBrowseTarget::Databases,
            Some(1),
            None,
            Some(secret),
            |_| Ok(reply(json!([secret]), true)),
        )
        .unwrap();
        assert!(page.items.is_empty());
        assert_eq!(page.next_cursor, Some(1));
    }

    #[test]
    fn mongo_browser_legacy_shapes_and_limits() {
        let collections = legacy_collections(None, |code| {
            assert!(code.contains("const target = db;"));
            Ok(reply(json!(["fixture"]), false))
        })
        .unwrap();
        assert_eq!(
            serde_json::to_value(collections).unwrap(),
            json!([{"name": "fixture", "documentCount": null}])
        );

        let json = legacy_documents("fixture", u32::MAX, None, |code| {
            assert!(code.contains("db.getCollection(\"fixture\").find({}).skip(0).limit(500)"));
            assert!(code.contains("JSON.stringify(doc)"));
            Ok(reply(json!([{"active": true}]), false))
        })
        .unwrap();
        assert_eq!(json, "[{\"active\":true}]");
        assert!(legacy_collections(None, |_| Ok(reply(json!(["fixture"]), true))).is_err());
    }

    #[test]
    #[ignore = "requires local Node to evaluate the generated script against a synthetic cursor"]
    fn mongo_browser_mock_mongosh() {
        // 夹具只实现所需的只读方法，未知操作会使 Node 非零退出。
        let fake_shell = r#"
import assert from 'node:assert/strict';
const docs = [{_id: 0, text: '数'.repeat(200000)}, {_id: 1, text: '😀'.repeat(140000)}, {_id: 2, text: 'ok'}, {_id: 3, ['\u0001'.repeat(180000) + '数']: 'drop this field', keep: 'ok'}, {_id: 4, text: 'end'}];
let offset = 0;
let end = 0;
const source = {
  sort(value) { assert.deepEqual(value, {_id: 1}); return this; },
  collation(value) { assert.deepEqual(value, {locale: 'simple'}); return this; },
  skip(value) { offset = value; return this; },
  limit(value) { end = Math.min(offset + value, docs.length); return this; },
  batchSize(value) { assert.equal(value, 1); return this; },
  maxTimeMS(value) { assert.equal(value, 4000); return this; },
  async hasNext() { return offset < end; },
  async next() { return docs[offset++]; },
  async close() { assert.ok(offset > 0); }
};
const db = {
  getSiblingDB(name) {
    assert.equal(name, 'fixture');
    return {getCollection(collection) {
      assert.equal(collection, 'a"; drop(); //');
      return {find(filter) { assert.deepEqual(filter, {}); return source; }};
    }};
  }
};
const EJSON = {stringify(value, replacer, spacing, options) {
  assert.deepEqual(options, {relaxed: false});
  const doc = {...value};
  if (Object.hasOwn(doc, '_id')) doc._id = {$numberInt: String(doc._id)};
  return JSON.stringify(doc, replacer, spacing);
}};
const print = console.log;
"#;
        let run = |expression: &str| run_fake_mongosh(fake_shell, expression);
        let target = || MongoBrowseTarget::Documents {
            database: "fixture".into(),
            collection: "a\"; drop(); //".into(),
        };
        let first = browse(target(), Some(3), None, None, run).unwrap();
        assert_eq!(first.items.len(), 1);
        assert_eq!(first.items[0]["_id"], json!({"$numberInt": "0"}));
        assert_eq!(first.next_cursor, Some(1));
        let second = browse(target(), Some(3), first.next_cursor, None, run).unwrap();
        assert_eq!(second.items.len(), 2);
        assert_eq!(second.items[0]["_id"], json!({"$numberInt": "1"}));
        assert_eq!(second.next_cursor, Some(3));
        let third = browse(target(), Some(3), second.next_cursor, None, run).unwrap();
        assert_eq!(
            third.items,
            vec![json!({"_id": {"$numberInt": "3"}, "keep": "ok"})]
        );
        assert!(third.truncated);
        assert_eq!(third.next_cursor, Some(4));
        let last = browse(target(), Some(3), third.next_cursor, None, run).unwrap();
        assert_eq!(last.items[0]["_id"], json!({"$numberInt": "4"}));
        assert_eq!(last.next_cursor, None);
    }

    #[test]
    #[ignore = "requires local Node to evaluate generated catalog commands"]
    fn mongo_browser_mock_mongosh_catalogs() {
        let fake_shell = r#"
import assert from 'node:assert/strict';
const entries = Array.from({length: 501}, (_, index) => ({name: String(500 - index).padStart(3, '0')}));
const db = {getSiblingDB(name) { return {async runCommand(command) {
  if (name === 'admin') {
    assert.deepEqual(command, {listDatabases: 1, nameOnly: true, authorizedDatabases: true, maxTimeMS: 4000});
    return {ok: 1, databases: entries};
  }
  assert.equal(name, 'fixture');
  if (command.listCollections) {
    assert.deepEqual(command, {listCollections: 1, nameOnly: true, authorizedCollections: true, cursor: {batchSize: 501}, maxTimeMS: 4000});
    return {ok: 1, cursor: {id: 9n, firstBatch: entries}};
  }
  assert.deepEqual(command, {killCursors: '$cmd.listCollections', cursors: [9n], maxTimeMS: 4000});
  return {ok: 1};
}}; }};
const print = console.log;
"#;
        for target in [
            MongoBrowseTarget::Databases,
            MongoBrowseTarget::Collections {
                database: "fixture".into(),
            },
        ] {
            let page = browse(target, Some(25), Some(499), None, |code| {
                run_fake_mongosh(fake_shell, code)
            })
            .unwrap();
            assert_eq!(page.items, vec!["499"]);
            assert_eq!(page.next_cursor, None);
            assert!(page.limit_reached);
        }
    }
}
