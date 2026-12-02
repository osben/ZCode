use serde_json::json;

use super::*;

#[test]
fn the_code_or_the_confirmed_message_is_a_rejection() {
    let coded = json!({"error": {"message": "x", "type": "invalid_request_error", "code": "invalid_encrypted_content"}});
    assert!(rejected(400, &coded.to_string()));
    let worded =
        r#"{"error":{"message":"The encrypted content for item rs_1 could not be verified."}}"#;
    assert!(rejected(400, worded));
    assert!(rejected(400, "encrypted_content has expired"));
    assert!(!rejected(500, &coded.to_string()));
    assert!(!rejected(
        400,
        r#"{"error":{"message":"The encrypted content is too long."}}"#
    ));
    assert!(!rejected(
        400,
        r#"{"error":{"message":"Item could not be verified."}}"#
    ));
    // A body that echoes the replayed input names the field without rejecting it.
    let echoed = json!({"error": {"message": "Request could not be verified: bad tool schema",
        "param": "input"}, "input": [{"type": "reasoning", "encrypted_content": "gAAA"}]});
    assert!(!rejected(400, &echoed.to_string()));
}

#[test]
fn strip_removes_every_reasoning_item_and_keeps_the_key_order() {
    let body = json!({"model": "m", "input": [
        {"role": "user", "content": "hi"},
        {"type": "reasoning", "id": "rs_1", "encrypted_content": "gAAA", "summary": []},
        {"type": "function_call", "call_id": "c", "name": "Read", "arguments": "{}"},
        {"type": "reasoning", "id": "rs_2", "encrypted_content": "gBBB", "summary": []},
    ], "store": false});
    let (stripped, ids) = strip(&serde_json::to_vec(&body).unwrap()).unwrap();
    assert_eq!(ids, ["rs_1", "rs_2"]);
    assert_eq!(
        String::from_utf8(stripped).unwrap(),
        r#"{"model":"m","input":[{"role":"user","content":"hi"},{"type":"function_call","call_id":"c","name":"Read","arguments":"{}"}],"store":false}"#
    );
    assert!(strip(br#"{"input":[{"role":"user","content":"hi"}]}"#).is_none());
}
