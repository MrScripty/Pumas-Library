use super::super::remote::tests::{body, chat, manifest};
use super::*;
use pumas_library::remote_providers::cost::ServedTier;

#[test]
fn a_chat_with_tools_becomes_a_generate_content_request() {
    let call = chat(
        "gemini",
        json!({
            "messages": [
                {"role": "developer", "content": "Be brief."},
                {"role": "user", "content": [
                    {"type": "text", "text": "Look"},
                    {"type": "image_url", "image_url": {"url": "data:image/png;base64,AAAA"}},
                    {"type": "input_audio", "input_audio": {"data": "BBBB", "format": "wav"}}]},
                {"role": "assistant", "tool_calls": [{"id": "c1", "type": "function",
                    "function": {"name": "f", "arguments": "{\"a\":1}"},
                    "extra_content": {"google": {"thought_signature": "sig"}}}]},
                {"role": "tool", "tool_call_id": "c1", "content": "plain"},
            ],
            "tools": [{"type": "function", "function": {"name": "f",
                "parameters": {"type": "object"}}}],
            "tool_choice": {"type": "function", "function": {"name": "f"}},
            "max_tokens": 9, "n": 2, "temperature": 0.5, "stop": ["END"], "seed": 4,
            "reasoning_effort": "low", "stream": true,
            "response_format": {"type": "json_schema", "json_schema": {"schema": {"type": "object"}}},
        }),
    )
    .unwrap();
    assert_eq!(
        call.path,
        "/v1beta/models/model-1:streamGenerateContent?alt=sse"
    );
    assert_eq!((call.most.answers, call.most.output_tokens), (2, Some(9)));
    assert!(call.most.media.contains(&RemoteModality::Audio));
    assert_eq!(
        body(call),
        json!({
            "systemInstruction": {"parts": [{"text": "Be brief."}]},
            "contents": [
                {"role": "user", "parts": [
                    {"text": "Look"},
                    {"inlineData": {"mimeType": "image/png", "data": "AAAA"}},
                    {"inlineData": {"mimeType": "audio/wav", "data": "BBBB"}}]},
                {"role": "model", "parts": [
                    {"functionCall": {"name": "f", "args": {"a": 1}}, "thoughtSignature": "sig"}]},
                {"role": "user", "parts": [
                    {"functionResponse": {"name": "f", "response": {"result": "plain"}}}]},
            ],
            "tools": [{"functionDeclarations": [
                {"name": "f", "parametersJsonSchema": {"type": "object"}}]}],
            "toolConfig": {"functionCallingConfig":
                {"mode": "ANY", "allowedFunctionNames": ["f"]}},
            "generationConfig": {"maxOutputTokens": 9, "candidateCount": 2, "temperature": 0.5,
                "stopSequences": ["END"], "seed": 4, "thinkingConfig": {"thinkingLevel": "low"},
                "responseMimeType": "application/json", "responseJsonSchema": {"type": "object"}},
        })
    );
}

#[test]
fn what_the_api_has_no_place_for_is_refused_by_name() {
    let picture = json!([{"role": "user", "content": [
        {"type": "image_url", "image_url": {"url": "https://example.com/a.png"}}]}]);
    let shown = json!([
        {"role": "assistant", "tool_calls": [{"id": "c1", "function": {"name": "f"}}]},
        {"role": "tool", "tool_call_id": "c1", "content": [{"type": "image_url",
            "image_url": {"url": "data:image/png;base64,AAAA"}}]}]);
    let old = json!([{"role": "assistant", "function_call": {"name": "f"}}]);
    let orphan = json!([{"role": "tool", "tool_call_id": "c9", "content": "x"}]);
    for (fields, named) in [
        (json!({"logit_bias": {"1": 2}}), "logit_bias"),
        (json!({"messages": picture}), "data URL"),
        (json!({"messages": orphan}), "tool call"),
        (json!({"parallel_tool_calls": false}), "parallel_tool_calls"),
        (json!({"messages": shown}), "tool's result"),
        (json!({"messages": old}), "function_call"),
    ] {
        let refused = chat("gemini", fields).unwrap_err();
        assert!(refused.contains(named), "{refused}");
    }
}

fn answer(answer: Value) -> Result<Answer, Unusable> {
    let Value::Object(answer) = answer else {
        panic!("an answer is an object")
    };
    Gemini.answer(&manifest("gemini"), GatewayEndpointKey::Chat, answer)
}

#[test]
fn a_refused_prompt_and_a_tool_call_are_answers() {
    let refused = answer(json!({"promptFeedback": {"blockReason": "SAFETY"},
        "usageMetadata": {"promptTokenCount": 4}}))
    .unwrap();
    assert_eq!(
        refused.body["choices"][0]["finish_reason"],
        "content_filter"
    );
    assert_eq!(refused.body["choices"][0]["message"]["content"], "");
    assert_eq!(refused.usage.unwrap().used.input_tokens, 4);

    let called = answer(
        json!({"responseId": "r", "candidates": [{"finishReason": "STOP",
        "content": {"parts": [{"text": "hm", "thought": true},
            {"functionCall": {"name": "f", "args": {"a": 1}}, "thoughtSignature": "sig"}]}}],
        "usageMetadata": {"promptTokenCount": 4, "toolUsePromptTokenCount": 3,
            "candidatesTokenCount": 2, "thoughtsTokenCount": 5, "serviceTier": "STANDARD"}}),
    )
    .unwrap();
    let choice = &called.body["choices"][0];
    assert_eq!(choice["finish_reason"], "tool_calls");
    assert_eq!(choice["message"]["reasoning_content"], "hm");
    assert_eq!(choice["message"]["content"], Value::Null);
    let call = &choice["message"]["tool_calls"][0];
    assert_eq!(
        call["function"],
        json!({"name": "f", "arguments": "{\"a\":1}"})
    );
    assert_eq!(call["extra_content"]["google"]["thought_signature"], "sig");
    let used = called.usage.unwrap().used;
    assert_eq!((used.input_tokens, used.output_tokens), (7, 7));
    assert_eq!(
        (used.reasoning_tokens, used.tier),
        (5, ServedTier::Standard)
    );
    // The two halves of a tool round trip fit together.
    let id = call["id"].as_str().unwrap();
    assert!(!id.is_empty());

    assert_eq!(
        answer(json!({"candidates": []})).unwrap_err(),
        Unusable::Invalid("it holds no result")
    );
}

#[test]
fn a_stream_is_whole_once_every_answer_has_finished() {
    let manifest = manifest("gemini");
    let mut stream = Gemini.events(&manifest, GatewayEndpointKey::Chat, 2, true);
    let part = |index: u64, finish: Value| {
        json!({"candidates": [{"index": index, "content": {"parts": [{"text": "a"}]},
            "finishReason": finish}],
            "usageMetadata": {"promptTokenCount": 4, "candidatesTokenCount": 2}})
        .to_string()
    };
    let first = stream.read(&part(0, json!("STOP"))).unwrap();
    assert_eq!(first[0]["choices"][0]["delta"]["role"], "assistant");
    assert!(!stream.finished());
    let last = stream.read(&part(1, json!("MAX_TOKENS"))).unwrap();
    assert_eq!(last[0]["choices"][0]["finish_reason"], "length");
    assert_eq!(last[1]["usage"]["completion_tokens"], 2);
    assert!(stream.finished() && !stream.ended());
}

#[test]
fn an_image_in_an_answer_is_given_on_and_counted_as_one() {
    let picture = |kind: &str, details: Value| {
        answer(
            json!({"candidates": [{"finishReason": "STOP", "content": {"parts": [
            {"text": "here"}, {"inlineData": {"mimeType": kind, "data": "AAAA"}}]}}],
            "usageMetadata": {"promptTokenCount": 4, "candidatesTokenCount": 1300,
                "candidatesTokensDetails": details}}),
        )
    };
    let details = json!([{"modality": "TEXT", "tokenCount": 10},
        {"modality": "IMAGE", "tokenCount": 1290}]);
    let made = picture("image/png", details).unwrap();
    assert_eq!(made.images, 1);
    let message = &made.body["choices"][0]["message"];
    assert_eq!(message["content"], "here");
    assert_eq!(
        message["images"][0]["image_url"]["url"],
        "data:image/png;base64,AAAA"
    );
    assert_eq!(made.usage.unwrap().used.image_tokens, Some(1290));
    // Figures that leave the image out say nothing of its price.
    let made = picture("image/png", Value::Null).unwrap();
    assert_eq!(made.usage.unwrap().used.image_tokens, None);
    assert!(picture("audio/wav", Value::Null).is_err());
    let text = answer(
        json!({"candidates": [{"content": {"parts": [{"text": "a"}]}}],
        "usageMetadata": {"promptTokenCount": 4, "candidatesTokenCount": 1}}),
    );
    assert_eq!(text.unwrap().usage.unwrap().used.image_tokens, Some(0));
}

#[test]
fn what_a_stream_sends_in_parts_can_be_put_together() {
    let manifest = manifest("gemini");
    let mut stream = Gemini.events(&manifest, GatewayEndpointKey::Chat, 1, false);
    let mut delta = |signature: &str| {
        let event = json!({"candidates": [{"content": {"parts": [
            {"text": "a", "thoughtSignature": signature},
            {"inlineData": {"mimeType": "image/png", "data": "AAAA"}}]}}]});
        stream.read(&event.to_string()).unwrap()[0]["choices"][0]["delta"].clone()
    };
    let (first, second) = (delta("s1"), delta("s2"));
    assert_eq!(first["images"][0]["index"], 0);
    assert_eq!(second["images"][0]["index"], 1);
    assert_eq!(first["extra_content"]["google"]["thought_signature"], "s1");
    assert_eq!(second.get("extra_content"), None);
    assert_eq!(stream.images(), 2);
}

#[test]
fn an_earlier_refusal_is_sent_as_text() {
    let call = chat(
        "gemini",
        json!({"messages": [{"role": "user", "content": "hi"},
        {"role": "assistant", "content": null, "refusal": "no", "reasoning_content": "hm"},
        {"role": "user", "content": "why?"}]}),
    )
    .unwrap();
    assert_eq!(body(call)["contents"][1]["parts"], json!([{"text": "no"}]));
}

#[test]
fn an_image_goes_back_with_the_signature_it_came_with() {
    let parts = json!([
        {"text": "Here.", "thoughtSignature": "s1"},
        {"inlineData": {"mimeType": "image/png", "data": "AAAA"}, "thoughtSignature": "s2"}]);
    let made = answer(json!({"candidates": [{"finishReason": "STOP",
        "content": {"parts": parts}}]}))
    .unwrap();
    let message = made.body["choices"][0]["message"].clone();
    let call = chat(
        "gemini",
        json!({"messages": [{"role": "user", "content": "draw"},
        message, {"role": "user", "content": "blue"}]}),
    );
    assert_eq!(body(call.unwrap())["contents"][1]["parts"], parts);
}
