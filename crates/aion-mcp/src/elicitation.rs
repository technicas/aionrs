use std::sync::Arc;

use async_trait::async_trait;
use serde_json::{Value, json};

use aion_protocol::elicitation::{ElicitationOutcome, ElicitationRequest};

use crate::protocol::ElicitationRequestParams;

/// Host-installed handler for MCP server `elicitation/create` requests.
///
/// Installed on a transport (stdio / SSE) so the client can declare the
/// `elicitation` capability and bridge server requests to the host UI.
#[async_trait]
pub trait ElicitationHandler: Send + Sync {
    async fn elicit(&self, request: ElicitationRequest) -> ElicitationOutcome;
}

fn jsonrpc_error(id: u64, code: i64, message: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": { "code": code, "message": message }
    })
}

/// Build the JSON-RPC response for a server→client request.
///
/// Unknown methods and missing handlers answer with JSON-RPC errors so the
/// server never waits forever; `elicitation/create` without a handler answers
/// `-32601` (the capability was not declared in that case).
pub(crate) async fn handle_server_request(
    id: u64,
    server: &str,
    method: &str,
    params: Value,
    handler: Option<Arc<dyn ElicitationHandler>>,
) -> Value {
    match method {
        "elicitation/create" => {
            let Some(handler) = handler else {
                return jsonrpc_error(id, -32601, "Client does not support elicitation");
            };
            let Ok(params) = serde_json::from_value::<ElicitationRequestParams>(params) else {
                return jsonrpc_error(id, -32602, "Invalid elicitation/create params");
            };
            let outcome = handler
                .elicit(ElicitationRequest {
                    server: server.to_string(),
                    message: params.message,
                    requested_schema: params.requested_schema,
                })
                .await;
            let mut result = json!({ "action": outcome.action });
            if let Some(content) = outcome.content {
                result["content"] = content;
            }
            json!({ "jsonrpc": "2.0", "id": id, "result": result })
        }
        other => jsonrpc_error(id, -32601, &format!("Method not found: {other}")),
    }
}

#[cfg(test)]
#[path = "elicitation_test.rs"]
mod elicitation_test;
