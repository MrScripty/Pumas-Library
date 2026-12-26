use super::super::remote::tests::{body, chat, manifest};
use super::*;
use pumas_library::remote_providers::cost::ServedTier;

fn sent(fields: Value) -> Value {
    body(chat("anthropic", fields).unwrap())
}

#[test]
fn a_chat_with_tools_becomes_a_messages_request() {
    let sent = sent(json!({
        "messages": [
            {"role": "system", "content": "Be brief."},
            {"role": "user", "content": [
                {"type": "text", "text": "Look", "cache_control": {"type": "ephemeral"}},
                {"type": "image_url", "image_url": {"url": "data:image/png;base64,AAAA"}},
                {"type": "image_url", "image_url": {"url": "https://example.com/a.png"}}]},
            {"role": "assistant", "content": null, "tool_calls": [
                {"id": "c1", "type": "function", "function": {"name": "f", "arguments": "{\"a\":1}"}},
                {"id": "c2", "type": "function", "function": {"name": "g", "arguments": ""}}]},
            {"role": "tool", "tool_call_id": "c1", "content": "one"},
            {"role": "tool", "tool_call_id": "c2", "content": "two"},
            {"role": "user", "content": "Go on"},
        ],
        "tools": [{"type": "function", "function": {"name": "f", "description": "d",
            "parameters": {"type": "object"}, "strict": true}}],
        "tool_choice": "required", "parallel_tool_calls": false,
        "stop": "END", "max_completion_tokens": 9, "reasoning_effort": "minimal",
        "response_format": {"type": "json_schema", "json_schema": {"schema": {"type": "object"}}},
        "user": "u1", "n": 1, "presence_penalty": 0,
    }));
    assert_eq!(
        sent,
        json!({
            "model": "model-1", "max_tokens": 9, "service_tier": "standard_only",
            "system": [{"type": "text", "text": "Be brief."}],
            "messages": [
                {"role": "user", "content": [
                    {"type": "text", "text": "Look", "cache_control": {"type": "ephemeral"}},
                    {"type": "image", "source":
                        {"type": "base64", "media_type": "image/png", "data": "AAAA"}},
                    {"type": "image", "source":
                        {"type": "url", "url": "https://example.com/a.png"}}]},
                {"role": "assistant", "content": [
                    {"type": "tool_use", "id": "c1", "name": "f", "input": {"a": 1}},
                    {"type": "tool_use", "id": "c2", "name": "g", "input": {}}]},
                {"role": "user", "content": [
                    {"type": "tool_result", "tool_use_id": "c1",
                        "content": [{"type": "text", "text": "one"}]},
                    {"type": "tool_result", "tool_use_id": "c2",
                        "content": [{"type": "text", "text": "two"}]},
                    {"type": "text", "text": "Go on"}]},
            ],
            "tools": [{"name": "f", "description": "d", "strict": true,
                "input_schema": {"type": "object"}}],
            "tool_choice": {"type": "any", "disable_parallel_tool_use": true},
            "stop_sequences": ["END"],
            "output_config": {"effort": "low",
                "format": {"type": "json_schema", "schema": {"type": "object"}}},
            "metadata": {"user_id": "u1"},
        })
    );
}

#[test]
fn the_models_own_limit_is_sent_when_the_caller_gives_none() {
    assert_eq!(sent(json!({}))["max_tokens"], 50);
}

#[test]
fn what_the_api_has_no_place_for_is_refused_by_name() {
    for (fields, named) in [
        (json!({"n": 2}), "\"n\""),
        (json!({"logprobs": true}), "\"logprobs\""),
        (json!({"seed": 1}), "\"seed\""),
        (
            json!({"response_format": {"type": "json_object"}}),
            "json_schema",
        ),
        (json!({"reasoning_effort": "none"}), "reasoning_effort"),
        (json!({"tools": [{"type": "web_search"}]}), "function"),
        (
            json!({"messages": [{"role": "user", "content": [{"type": "input_audio"}]}]}),
            "input_audio",
        ),
        (json!({"messages": []}), "messages"),
    ] {
        let refused = chat("anthropic", fields).unwrap_err();
        assert!(refused.contains(named), "{refused}");
    }
}

fn events(events: &[Value], with_usage: bool) -> (Vec<Value>, Box<dyn Events>) {
    let manifest = manifest("anthropic");
    let mut stream = AnthropicMessages.events(&manifest, GatewayEndpointKey::Chat, 1, with_usage);
    let mut chunks = Vec::new();
    for event in events {
        let read = stream.read(&event.to_string()).unwrap();
        chunks.extend(read.into_iter().map(Value::Object));
    }
    (chunks, stream)
}

#[test]
fn a_streamed_tool_call_and_thinking_come_in_openai_chunks() {
    let (chunks, stream) = events(
        &[
            json!({"type": "message_start", "message": {"id": "msg_1", "usage":
                {"input_tokens": 3, "cache_creation_input_tokens": 2,
                    "cache_creation": {"ephemeral_1h_input_tokens": 2}, "output_tokens": 1}}}),
            json!({"type": "content_block_start", "index": 0,
                "content_block": {"type": "thinking", "thinking": ""}}),
            json!({"type": "content_block_delta", "index": 0,
                "delta": {"type": "thinking_delta", "thinking": "hm"}}),
            json!({"type": "content_block_delta", "index": 0,
                "delta": {"type": "signature_delta", "signature": "s"}}),
            json!({"type": "content_block_stop", "index": 0}),
            json!({"type": "content_block_start", "index": 1,
                "content_block": {"type": "redacted_thinking", "data": "d"}}),
            json!({"type": "content_block_stop", "index": 1}),
            json!({"type": "content_block_start", "index": 1,
                "content_block": {"type": "tool_use", "id": "t1", "name": "f", "input": {}}}),
            json!({"type": "content_block_delta", "index": 1,
                "delta": {"type": "input_json_delta", "partial_json": "{\"a\":1}"}}),
            json!({"type": "a_later_addition"}),
            json!({"type": "message_delta", "delta": {"stop_reason": "tool_use"},
                "usage": {"output_tokens": 8, "output_tokens_details": {"thinking_tokens": 2}}}),
            json!({"type": "message_stop"}),
        ],
        true,
    );
    let delta = |index: usize| &chunks[index]["choices"][0]["delta"];
    assert_eq!(delta(1)["reasoning_content"], "hm");
    let block = |index: usize| &delta(index)["extra_content"]["anthropic"]["thinking_blocks"][0];
    assert_eq!(
        block(2),
        &json!({"type": "thinking", "thinking": "hm", "signature": "s", "index": 0})
    );
    assert_eq!(
        block(3),
        &json!({"type": "redacted_thinking", "data": "d", "index": 1})
    );
    assert_eq!(delta(4)["tool_calls"][0]["id"], "t1");
    assert_eq!(delta(4)["tool_calls"][0]["function"]["name"], "f");
    assert_eq!(
        delta(5)["tool_calls"][0]["function"]["arguments"],
        "{\"a\":1}"
    );
    assert_eq!(chunks[6]["choices"][0]["finish_reason"], "tool_calls");
    assert_eq!(chunks[7]["usage"]["completion_tokens"], 8);
    assert_eq!(chunks.len(), 8);
    let used = stream.usage().unwrap().used;
    assert_eq!((used.input_tokens, used.cache_write_tokens), (5, 2));
    assert_eq!(
        (used.long_cache_write_tokens, used.reasoning_tokens),
        (Some(2), 2)
    );
    assert!(stream.finished() && stream.ended());
}

#[test]
fn a_block_in_no_known_form_is_passed_over() {
    for block in [
        json!("text"),
        json!([1]),
        json!({"thinking": 1}),
        Value::Null,
    ] {
        let (chunks, _) = events(
            &[
                json!({"type": "content_block_start", "content_block": block}),
                json!({"type": "content_block_delta",
                    "delta": {"type": "thinking_delta", "thinking": "hm", "signature": "s"}}),
                json!({"type": "content_block_stop"}),
            ],
            true,
        );
        let deltas: Vec<_> = (chunks.iter())
            .map(|chunk| &chunk["choices"][0]["delta"])
            .collect();
        assert_eq!(deltas, [&json!({"reasoning_content": "hm"})], "{block}");
    }
}

#[test]
fn signed_thinking_goes_back_with_the_tool_call_it_led_to() {
    let content = json!([
        {"type": "thinking", "thinking": "hm", "signature": "s"},
        {"type": "redacted_thinking", "data": "d"},
        {"type": "text", "text": "Let me look."},
        {"type": "tool_use", "id": "t1", "name": "f", "input": {"a": 1}},
    ]);
    let answer = json!({"id": "m", "content": content, "stop_reason": "tool_use",
        "usage": {"input_tokens": 3, "output_tokens": 4}});
    let answer = AnthropicMessages
        .answer(
            &manifest("anthropic"),
            GatewayEndpointKey::Chat,
            answer.as_object().unwrap().clone(),
        )
        .unwrap();
    let mut message = answer.body["choices"][0]["message"].clone();
    let result = json!({"role": "tool", "tool_call_id": "t1", "content": "one"});
    let ask = |message: &Value| {
        let hello = json!({"role": "user", "content": "Hello"});
        chat("anthropic", json!({"messages": [hello, message, result]}))
    };
    let back = body(ask(&message).unwrap());
    assert_eq!(back["messages"][1]["content"], content);

    // A stream's blocks have an index, which the API does not know.
    message["extra_content"]["anthropic"]["thinking_blocks"][0]["index"] = json!(0);
    assert_eq!(body(ask(&message).unwrap()), back);

    let blocks = &mut message["extra_content"]["anthropic"]["thinking_blocks"];
    blocks[0]["signature"] = Value::Null;
    let refusal = ask(&message).err().unwrap();
    assert!(
        refusal.contains("messages[1]: a thinking block"),
        "{refusal}"
    );
}

#[test]
fn work_priced_otherwise_is_not_priced_as_usual() {
    let usage = |extra: Value| {
        let mut usage = json!({"input_tokens": 3, "output_tokens": 4});
        usage
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        let answer = json!({"id": "m", "content": [{"type": "text", "text": "a"}], "usage": usage});
        let Value::Object(answer) = answer else {
            unreachable!()
        };
        let manifest = manifest("anthropic");
        AnthropicMessages
            .answer(&manifest, GatewayEndpointKey::Chat, answer)
            .unwrap()
            .usage
            .unwrap()
            .used
    };
    assert_eq!(usage(json!({"inference_geo": "global"})).uncounted, None);
    for extra in [
        json!({"inference_geo": "us"}),
        json!({"speed": "fast"}),
        json!({"server_tool_use": {"web_search_requests": 1}}),
    ] {
        assert!(usage(extra.clone()).uncounted.is_some(), "{extra}");
    }
    assert_eq!(
        usage(json!({"service_tier": "priority"})).tier,
        ServedTier::Named("priority".into())
    );
}

#[test]
fn a_streamed_tool_call_without_arguments_has_empty_ones() {
    let (chunks, _) = events(
        &[
            json!({"type": "content_block_start", "index": 0,
                "content_block": {"type": "tool_use", "id": "t1", "name": "f", "input": {}}}),
            json!({"type": "content_block_delta", "index": 0,
                "delta": {"type": "input_json_delta", "partial_json": ""}}),
            json!({"type": "content_block_stop", "index": 0}),
            json!({"type": "content_block_start", "index": 1,
                "content_block": {"type": "tool_use", "id": "t2", "name": "g", "input": {}}}),
            json!({"type": "content_block_delta", "index": 1,
                "delta": {"type": "input_json_delta", "partial_json": "{\"a\":1}"}}),
            json!({"type": "content_block_stop", "index": 1}),
        ],
        false,
    );
    let mut arguments = [String::new(), String::new()];
    for chunk in &chunks {
        let call = &chunk["choices"][0]["delta"]["tool_calls"][0];
        let index = call["index"].as_u64().unwrap() as usize;
        arguments[index] += call["function"]["arguments"].as_str().unwrap();
    }
    assert_eq!(arguments, ["{}", "{\"a\":1}"]);
}
