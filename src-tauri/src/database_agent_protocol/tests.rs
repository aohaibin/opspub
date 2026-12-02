use super::*;
use serde_json::{json, Value};

const ID: &str = "12345678-1234-4234-8234-123456789abc";
const TARGET: &str = "87654321-1234-4234-8234-123456789abc";
const REFERENCE: &str = "cr_56341278-1234-4234-8234-123456789abc";
const CURSOR: &str = "cur_21436587-1234-4234-8234-123456789abc";

fn request(method: &str, params: Value) -> Value {
    json!({"jsonrpc":"2.0", "id":ID, "method":method, "params":params})
}

fn connection() -> Value {
    json!({"connection_ref": REFERENCE, "timeoutMs": 2_000})
}

fn target(namespace: &str, name: &str) -> Value {
    json!({"namespace":namespace,"name":name})
}

fn decoded(wire: Value) -> Request {
    Request::decode(&wire.to_string()).unwrap_or_else(|failure| panic!("{:?}", failure.error))
}

fn rejected(wire: &str, expected: RpcError, expected_id: Option<&str>) {
    let Err(failure) = Request::decode(wire) else {
        panic!("应拒绝协议请求");
    };
    assert_eq!(failure.error, expected);
    assert_eq!(failure.id.map(String::from).as_deref(), expected_id);
}

fn response<T: serde::de::DeserializeOwned>(wire: Value) -> Response<T> {
    serde_json::from_value(wire).expect("应匹配原请求的响应类型")
}

#[test]
fn round_trips_named_requests_and_read_only_capabilities() {
    for (method, params) in [
        ("agent.negotiate", json!({"supportedVersions":[1]})),
        ("agent.capabilities", json!({})),
        ("agent.cancel", json!({"requestId": TARGET})),
        ("db.testConnection", connection()),
        (
            "db.listNamespaces",
            json!({"connection":connection(), "page":{"limit":1}}),
        ),
        (
            "db.listObjects",
            json!({"connection":connection(), "namespace":"north", "page":{"limit":200,"cursor":CURSOR}}),
        ),
        (
            "db.inspectObject",
            json!({"connection":connection(), "object":target("north","Order Detail"), "page":{"limit":1}}),
        ),
        (
            "db.readRows",
            json!({"connection":connection(), "object":target("north","库存"), "page":{"limit":1}}),
        ),
    ] {
        let wire = request(method, params);
        let decoded = decoded(wire.clone());
        assert_eq!(String::from(decoded.id()), ID);
        assert_eq!(serde_json::to_value(decoded).expect("序列化请求"), wire);
    }

    let capabilities: Response<Capabilities> = response(json!({
        "jsonrpc":"2.0", "id":ID, "result":{"capabilities":["listNamespaces","listObjects","readRows"]}
    }));
    let Response::Success(capabilities) = capabilities else {
        panic!("应返回能力清单");
    };
    assert_eq!(
        capabilities.result.capabilities,
        [
            Capability::ListNamespaces,
            Capability::ListObjects,
            Capability::ReadRows
        ]
    );
    let unsupported = json!({"capabilities":["executeWrite"]});
    assert!(serde_json::from_value::<Capabilities>(unsupported).is_err());
}

#[test]
fn negotiates_only_an_offered_supported_version() {
    let offered = decoded(request(
        "agent.negotiate",
        json!({"supportedVersions":[3,1,2]}),
    ));
    let Call::Negotiate(params) = offered.call() else {
        panic!("应匹配握手请求");
    };
    let selected = params.negotiate().expect("双方支持 v1");
    assert_eq!(selected.protocol_version, 1);
    assert!(params.verify_selection(&selected).is_ok());
    assert_eq!(
        params.verify_selection(&Negotiated {
            protocol_version: 3
        }),
        Err(RpcError::VersionMismatch)
    );
    let wire = serde_json::to_value(Success::new(offered.id(), selected)).expect("序列化握手结果");
    assert_eq!(
        wire,
        json!({"jsonrpc":"2.0","id":ID,"result":{"protocolVersion":1}})
    );
    assert!(matches!(response::<Negotiated>(wire), Response::Success(_)));
    let incompatible = NegotiateParams {
        supported_versions: vec![2, 9],
    };
    assert!(matches!(
        incompatible.negotiate(),
        Err(RpcError::VersionMismatch)
    ));
    for invalid_offer in [json!([]), json!([0, 1]), json!(["1"])] {
        let wire = request(
            "agent.negotiate",
            json!({"supportedVersions":invalid_offer}),
        );
        rejected(&wire.to_string(), RpcError::InvalidParams, Some(ID));
    }
}

#[test]
fn rejects_invalid_json_envelopes_and_methods() {
    rejected("{", RpcError::ParseError, None);
    rejected(r#"{"id":7,"bad":}"#, RpcError::ParseError, None);
    for wire in [
        json!([request("agent.capabilities", json!({}))]),
        json!(["2.0", ID, "agent.capabilities", {}]),
        json!({"jsonrpc":"2.0","method":"agent.capabilities","params":{}}),
        json!({"jsonrpc":"1.0","id":ID,"method":"agent.capabilities","params":{}}),
        json!({"jsonrpc":"2.0","id":ID,"method":"agent.capabilities","params":{},"token":"synthetic"}),
    ] {
        rejected(&wire.to_string(), RpcError::InvalidRequest, None);
    }
    for id in [
        json!(1),
        Value::Null,
        json!(""),
        json!(ID.to_uppercase()),
        json!("12345678-1234-1234-8234-123456789abc"),
    ] {
        let mut wire = request("agent.capabilities", json!({}));
        wire["id"] = id;
        rejected(&wire.to_string(), RpcError::InvalidRequest, None);
    }
    for method in ["db.execute", "db.executeWrite", "shell.run"] {
        rejected(
            &request(method, json!({})).to_string(),
            RpcError::MethodNotFound,
            Some(ID),
        );
    }
}

#[test]
fn rejects_invalid_references_credentials_and_parameter_shapes() {
    for params in [
        json!([REFERENCE, 2_000]),
        json!(null),
        json!({"connectionRef":REFERENCE,"timeoutMs":2_000}),
        json!({"connection_ref":"database-42","timeoutMs":2_000}),
        json!({"connection_ref":ID,"timeoutMs":2_000}),
        json!({"connection_ref":REFERENCE,"timeoutMs":0}),
        json!({"connection_ref":REFERENCE,"timeoutMs":60_001}),
        json!({"connection_ref":REFERENCE,"timeoutMs":2_000,"password":"synthetic"}),
        json!({"connection_ref":REFERENCE,"timeoutMs":2_000,"dsn":"synthetic"}),
    ] {
        rejected(
            &request("db.testConnection", params).to_string(),
            RpcError::InvalidParams,
            Some(ID),
        );
    }
    for params in [
        json!({"connection":[REFERENCE,2_000],"object":target("north","items"),"page":{}}),
        json!({"connection":connection(),"object":target("north","items"),"page":[10,null]}),
        json!({"connection":connection(),"object":target("north","items"),"page":{"limit":0}}),
        json!({"connection":connection(),"object":target("north","items"),"page":{"limit":201}}),
        json!({"connection":connection(),"object":target("north","items"),"page":{"cursor":REFERENCE}}),
        json!({"connection":connection(),"object":target("north","  "),"page":{}}),
        json!({"connection":connection(),"object":target("north","x\0y"),"page":{}}),
        json!({"connection":connection(),"object":target("north",&"x".repeat(257)),"page":{}}),
        json!({"connection":connection(),"object":target("north","items"),"page":{},"sql":"SELECT 1"}),
    ] {
        rejected(
            &request("db.readRows", params).to_string(),
            RpcError::InvalidParams,
            Some(ID),
        );
    }
    let duplicate = format!(
        r#"{{"jsonrpc":"2.0","id":"{ID}","method":"db.testConnection","params":{{"connection_ref":"{REFERENCE}","timeoutMs":1,"timeoutMs":2}}}}"#
    );
    rejected(&duplicate, RpcError::InvalidParams, Some(ID));
}

#[test]
fn represents_bounded_pages_with_existing_metadata_shapes() {
    let wire = request(
        "db.listObjects",
        json!({"connection":connection(),"namespace":"north","page":{}}),
    );
    let decoded = decoded(wire);
    let Call::ListObjects(params) = decoded.call() else {
        panic!("应匹配列表请求");
    };
    assert_eq!(u16::from(params.page.limit), 200);
    assert!(params.page.cursor.is_none());
    let wire = json!({"jsonrpc":"2.0","id":ID,"result":{
        "namespace":"north","items":[{"name":"inventory","tableType":"TABLE"}],"nextCursor":CURSOR
    }});
    let Ok(Reply::Objects(result)) = decoded.decode_response(&wire.to_string()) else {
        panic!("应匹配表列表");
    };
    assert_eq!(result.items[0].name, "inventory");
    assert_eq!(
        serde_json::to_value(Success::new(decoded.id(), result)).expect("序列化表列表"),
        wire
    );
    let wire = json!({"jsonrpc":"2.0","id":ID,"result":{
        "object":target("north","inventory"),"columns":["item","quantity"],"rows":[["a",null]],"nextCursor":null
    }});
    assert!(
        matches!(response::<RowPage>(wire), Response::Success(result) if result.result.rows[0][1].is_none())
    );
}

#[test]
fn uses_stable_error_codes_and_drops_peer_diagnostics() {
    let mut seen = std::collections::HashSet::new();
    for &(error, code, _) in ERRORS {
        assert!(seen.insert(code));
        let wire = json!({"jsonrpc":"2.0","id":ID,"error":{"code":code,"message":"synthetic peer diagnostic"}});
        let typed = response::<EmptyParams>(wire);
        assert!(matches!(&typed, Response::Failure(failure) if failure.error == error));
        let encoded = serde_json::to_value(typed).expect("序列化错误");
        assert_eq!(encoded["error"]["code"], code);
        assert_ne!(encoded["error"]["message"], "synthetic peer diagnostic");
    }
    assert_eq!(
        RpcError::AuthRequired.resource_code(),
        "RESOURCE_AUTH_REQUIRED"
    );
    assert_eq!(
        RpcError::VersionMismatch.resource_code(),
        "RESOURCE_AGENT_UNAVAILABLE"
    );
    assert_eq!(
        RpcError::ConnectTimeout.resource_code(),
        "RESOURCE_CONNECT_TIMEOUT"
    );
    assert_eq!(RpcError::Cancelled.resource_code(), "RESOURCE_CANCELLED");
    let uncorrelated = serde_json::to_value(Failure::uncorrelated(UncorrelatedError::Parse))
        .expect("序列化解析错误");
    assert_eq!(
        uncorrelated,
        json!({"jsonrpc":"2.0","id":null,"error":{"code":-32700,"message":"Parse error"}})
    );
    assert!(
        matches!(response::<EmptyParams>(uncorrelated), Response::Failure(failure) if failure.id.is_none())
    );
    for invalid in [
        json!({"jsonrpc":"2.0","error":{"code":-32700,"message":"Parse error"}}),
        json!({"jsonrpc":"2.0","id":ID,"error":{"code":-31999,"message":"unknown"}}),
        json!({"jsonrpc":"2.0","id":ID,"error":[-32700,"Parse error"]}),
        json!({"jsonrpc":"2.0","id":ID,"result":{},"error":{"code":-32700,"message":"Parse error"}}),
        json!({"jsonrpc":"2.0","id":ID,"result":[]}),
        json!(["2.0", ID, {}]),
    ] {
        assert!(serde_json::from_value::<Response<EmptyParams>>(invalid).is_err());
    }
}

#[test]
fn separates_cancel_acknowledgment_from_the_target_terminal_response() {
    let wire = request("agent.cancel", json!({"requestId":TARGET}));
    let cancel = decoded(wire);
    let Call::Cancel(params) = cancel.call() else {
        panic!("应匹配取消请求");
    };
    let ack = json!({"jsonrpc":"2.0","id":ID,"result":{"outcome":"requested"}});
    assert!(
        matches!(response::<CancelResult>(ack), Response::Success(result)
        if result.id == cancel.id() && result.result.outcome == CancelOutcome::Requested)
    );
    let inactive = json!({"jsonrpc":"2.0","id":ID,"result":{"outcome":"notPending"}});
    assert!(
        matches!(response::<CancelResult>(inactive), Response::Success(result)
        if result.result.outcome == CancelOutcome::NotPending)
    );
    for (code, expected) in [
        (-32005, RpcError::ConnectTimeout),
        (-32006, RpcError::OperationTimeout),
        (-32007, RpcError::Cancelled),
    ] {
        let terminal =
            json!({"jsonrpc":"2.0","id":TARGET,"error":{"code":code,"message":"synthetic"}});
        assert!(
            matches!(response::<RowPage>(terminal), Response::Failure(result)
            if result.id == Some(params.request_id) && result.error == expected)
        );
    }
    let self_cancel = request("agent.cancel", json!({"requestId":ID}));
    rejected(&self_cancel.to_string(), RpcError::InvalidParams, Some(ID));
}

fn success(result: Value) -> String {
    json!({"jsonrpc":"2.0","id":ID,"result":result}).to_string()
}

fn response_rejected(request: &Request, wire: &str, expected: ResponseError) {
    assert_eq!(request.decode_response(wire).err(), Some(expected));
}

#[test]
fn rework_namespace_locates_same_name_objects_and_checks_response_target() {
    let list = decoded(request(
        "db.listNamespaces",
        json!({"connection":connection(),"page":{}}),
    ));
    let Ok(Reply::Namespaces(namespaces)) = list.decode_response(&success(json!({
        "items":["north","south"],"nextCursor":null
    }))) else {
        panic!("应返回两个命名空间");
    };
    let mut targets = Vec::new();
    for (namespace, other) in [("north", "south"), ("south", "north")] {
        let list = decoded(request(
            "db.listObjects",
            json!({
                "connection":connection(),"namespace":namespace,"page":{"cursor":CURSOR}
            }),
        ));
        let page = |namespace| {
            success(json!({
                "namespace":namespace,"items":[{"name":"inventory","tableType":"TABLE"}],"nextCursor":null
            }))
        };
        assert!(matches!(
            list.decode_response(&page(namespace)),
            Ok(Reply::Objects(_))
        ));
        response_rejected(&list, &page(other), ResponseError::TargetMismatch);
        for (method, result) in [
            ("db.inspectObject", json!({"items":[],"nextCursor":null})),
            (
                "db.readRows",
                json!({"columns":["item"],"rows":[["a"]],"nextCursor":null}),
            ),
        ] {
            let wire = request(
                method,
                json!({
                "connection":connection(),"object":target(namespace,"inventory"),"page":{"limit":200}
                }),
            );
            let call = decoded(wire.clone());
            let locator = match call.call() {
                Call::InspectObject(params) | Call::ReadRows(params) => &params.object,
                _ => panic!("应匹配结构化对象请求"),
            };
            targets.push(locator.clone());
            assert_eq!(serde_json::to_value(&call).expect("序列化结构化目标"), wire);
            let mut matching = result;
            matching["object"] = target(namespace, "inventory");
            assert!(call.decode_response(&success(matching.clone())).is_ok());
            matching["object"] = target(other, "inventory");
            response_rejected(&call, &success(matching), ResponseError::TargetMismatch);
        }
    }
    assert_eq!(namespaces.items.len(), 2);
    assert!(targets[0] == targets[1] && targets[2] == targets[3] && targets[0] != targets[2]);
    for object in [
        json!("north.inventory"),
        json!(["north", "inventory"]),
        json!({"name":"inventory"}),
        target("", "inventory"),
        target("north\0", "inventory"),
    ] {
        rejected(
            &request(
                "db.readRows",
                json!({"connection":connection(),"object":object,"page":{}}),
            )
            .to_string(),
            RpcError::InvalidParams,
            Some(ID),
        );
    }
    rejected(
        &request(
            "db.listObjects",
            json!({"connection":connection(),"page":{}}),
        )
        .to_string(),
        RpcError::InvalidParams,
        Some(ID),
    );
    let dotted = decoded(request(
        "db.readRows",
        json!({
            "connection":connection(),"object":target("north","inventory.part"),"page":{}
        }),
    ));
    assert!(matches!(dotted.call(), Call::ReadRows(params)
        if String::from(params.object.name.clone()) == "inventory.part"));
}

#[test]
fn rework_response_correlates_method_id_and_page_limit() {
    let column = json!({"name":"quantity","dataType":"integer","nullable":true,
        "defaultValue":null,"primaryKey":false,"autoIncrement":false,"comment":null});
    for (method, selector, result, count_field, item) in [
        (
            "db.listNamespaces",
            json!({}),
            json!({}),
            "items",
            json!("north"),
        ),
        (
            "db.listObjects",
            json!({"namespace":"north"}),
            json!({"namespace":"north"}),
            "items",
            json!({"name":"inventory","tableType":"TABLE"}),
        ),
        (
            "db.inspectObject",
            json!({"object":target("north","inventory")}),
            json!({"object":target("north","inventory")}),
            "items",
            column,
        ),
        (
            "db.readRows",
            json!({"object":target("north","inventory")}),
            json!({"object":target("north","inventory"),"columns":["item"]}),
            "rows",
            json!(["a"]),
        ),
    ] {
        let mut params = selector;
        params["connection"] = connection();
        params["page"] = json!({"limit":1});
        let one = decoded(request(method, params.clone()));
        params["page"] = json!({});
        let default = decoded(request(method, params));
        let mut page = result;
        page["nextCursor"] = json!(CURSOR);
        page[count_field] = json!([item.clone()]);
        let valid = success(page.clone());
        assert!(one.decode_response(&valid).is_ok());
        response_rejected(&one, &valid.replace(ID, TARGET), ResponseError::IdMismatch);
        response_rejected(
            &one,
            &success(json!({"latencyMs": 5})),
            ResponseError::InvalidEnvelopeOrResult,
        );
        page[count_field] = json!([item.clone(), item.clone()]);
        response_rejected(
            &one,
            &success(page.clone()),
            ResponseError::PageLimitExceeded,
        );
        page[count_field] = json!(vec![item.clone(); 200]);
        assert!(default.decode_response(&success(page.clone())).is_ok());
        page[count_field] = json!(vec![item; 201]);
        response_rejected(&default, &success(page), ResponseError::PageLimitExceeded);
    }

    let rows = decoded(request(
        "db.readRows",
        json!({
            "connection":connection(),"object":target("north","inventory"),"page":{"limit":1}
        }),
    ));
    for row in [json!([]), json!(["a", "b"])] {
        response_rejected(
            &rows,
            &success(json!({"object":target("north","inventory"),
            "columns":["item"],"rows":[row],"nextCursor":null})),
            ResponseError::RowWidthMismatch,
        );
    }
    let list = decoded(request(
        "db.listObjects",
        json!({"connection":connection(),"namespace":"north","page":{}}),
    ));
    response_rejected(
        &list,
        &success(json!({
            "namespace":"north","items":[["inventory","TABLE"]],"nextCursor":null
        })),
        ResponseError::InvalidEnvelopeOrResult,
    );
    let columns = decoded(request(
        "db.inspectObject",
        json!({"connection":connection(),"object":target("north","inventory"),"page":{}}),
    ));
    response_rejected(
        &columns,
        &success(json!({
            "object":target("north","inventory"),"items":[["quantity","integer",true,null,false,false,null]],"nextCursor":null
        })),
        ResponseError::InvalidEnvelopeOrResult,
    );
}

#[test]
fn rework_failure_requires_id_for_every_correlatable_error() {
    let read = decoded(request(
        "db.readRows",
        json!({
            "connection":connection(),"object":target("north","inventory"),"page":{}
        }),
    ));
    let cancel = decoded(request("agent.cancel", json!({"requestId":TARGET})));
    let terminal = Failure::for_request(read.id(), RpcError::Cancelled);
    let json = serde_json::to_string(&terminal).expect("序列化关联终态");
    assert!(
        matches!(read.decode_response(&json), Ok(Reply::Failure(failure))
        if failure.id() == Some(read.id()) && failure.error() == RpcError::Cancelled)
    );
    response_rejected(&cancel, &json, ResponseError::InvalidEnvelopeOrResult);
    response_rejected(&read, &json.replace(ID, TARGET), ResponseError::IdMismatch);

    for &(kind, code, _) in ERRORS {
        let wire = json!({"jsonrpc":"2.0","id":null,"error":{"code":code,"message":"synthetic"}});
        let raw = wire.to_string();
        let decoded = serde_json::from_str::<Failure>(&raw);
        if matches!(kind, RpcError::ParseError | RpcError::InvalidRequest) {
            assert!(
                matches!(decoded, Ok(failure) if failure.id().is_none() && failure.error() == kind)
            );
            response_rejected(&read, &raw, ResponseError::IdMismatch);
        } else {
            assert!(decoded.is_err());
            response_rejected(&read, &raw, ResponseError::InvalidEnvelopeOrResult);
        }
        let mut missing = wire;
        missing
            .as_object_mut()
            .expect("错误信封是对象")
            .remove("id");
        assert!(serde_json::from_str::<Failure>(&missing.to_string()).is_err());
    }
    let invalid = json.replace(ID, "bad-id");
    assert!(serde_json::from_str::<Failure>(&invalid).is_err());
    let wrong_version = json.replace("2.0", "1.0");
    assert!(serde_json::from_str::<Failure>(&wrong_version).is_err());
    let invalid_request = Failure::uncorrelated(UncorrelatedError::InvalidRequest);
    assert_eq!(
        serde_json::to_value(invalid_request).expect("序列化无效信封")["id"],
        Value::Null
    );
}
