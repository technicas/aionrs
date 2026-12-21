use std::sync::Arc;

use async_trait::async_trait;
use serde_json::{Value, json};

use aion_protocol::elicitation::{ElicitationOutcome, ElicitationRequest};

use super::*;

struct StaticHandler {
    outcome: ElicitationOutcome,
}

#[async_trait]
impl ElicitationHandler for StaticHandler {
    async fn elicit(&self, _request: ElicitationRequest) -> ElicitationOutcome {
        self.outcome.clone()
    }
}

fn handler(outcome: ElicitationOutcome) -> Option<Arc<dyn ElicitationHandler>> {
    Some(Arc::new(StaticHandler { outcome }))
}

#[tokio::test]
async fn elicitation_create_returns_accept_with_content() {
    let response = handle_server_request(
        7,
        "aionui-cua",
        "elicitation/create",
        json!({ "message": "Allow CUA to control Notepad?", "requestedSchema": { "type": "object" } }),
        handler(ElicitationOutcome::accept(json!({ "allow": true }))),
    )
    .await;

    assert_eq!(response["jsonrpc"], "2.0");
    assert_eq!(response["id"], 7);
    assert_eq!(response["result"]["action"], "accept");
    assert_eq!(response["result"]["content"], json!({ "allow": true }));
    assert!(response.get("error").is_none());
}

#[tokio::test]
async fn elicitation_create_decline_omits_content() {
    let response = handle_server_request(
        8,
        "aionui-cua",
        "elicitation/create",
        json!({ "message": "Allow?" }),
        handler(ElicitationOutcome::decline()),
    )
    .await;

    assert_eq!(response["id"], 8);
    assert_eq!(response["result"]["action"], "decline");
    assert!(response["result"].get("content").is_none());
}

#[tokio::test]
async fn elicitation_create_without_handler_returns_method_not_found() {
    let response = handle_server_request(
        9,
        "aionui-cua",
        "elicitation/create",
        json!({ "message": "Allow?" }),
        None,
    )
    .await;

    assert_eq!(response["id"], 9);
    assert_eq!(response["error"]["code"], -32601);
    assert!(response.get("result").is_none());
}

#[tokio::test]
async fn elicitation_create_with_invalid_params_returns_invalid_params() {
    let response = handle_server_request(
        10,
        "aionui-cua",
        "elicitation/create",
        json!({ "requestedSchema": {} }),
        handler(ElicitationOutcome::cancel()),
    )
    .await;

    assert_eq!(response["error"]["code"], -32602);
}

#[tokio::test]
async fn unknown_server_request_returns_method_not_found() {
    let response = handle_server_request(
        11,
        "srv",
        "sampling/createMessage",
        Value::Null,
        handler(ElicitationOutcome::cancel()),
    )
    .await;

    assert_eq!(response["id"], 11);
    assert_eq!(response["error"]["code"], -32601);
    assert!(
        response["error"]["message"]
            .as_str()
            .unwrap()
            .contains("sampling/createMessage")
    );
}
