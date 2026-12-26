//! A list of texts, given to a runtime in parts.
//!
//! llama.cpp runs every text of an embeddings or rerank request, and every
//! question to a decision model, as a request of its own. One long list would
//! take all its slots, the owner's included, until it is done. From the
//! network, a part never has more texts than there are free turns, and turns
//! are given back after it.

use super::admission::{Turn, Turns};
use super::request_rules::BodyRules;
use axum::body::Bytes;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::{json, Map, Value};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

/// The answers of all parts together; what a runtime may answer at once.
const MAX_ANSWER_BYTES: usize = crate::contract::model_operations::MAX_BYTES;

/// Where a request holds its list, and its answer the list of results.
struct Lists {
    /// The object with the list: the body itself, or this one in it.
    asked_within: Option<&'static str>,
    asked: &'static str,
    answered_within: Option<&'static str>,
    answered: &'static str,
    /// The object that may hold `top_n`: the body itself, or this one in it.
    best_within: Option<&'static str>,
}

impl Lists {
    fn of(rules: BodyRules, body: &Value) -> Option<Self> {
        let of_route = |asked, answered| Self {
            asked_within: None,
            asked,
            answered_within: None,
            answered,
            best_within: None,
        };
        let typed = |asked, answered| Self {
            asked_within: Some("input"),
            asked,
            answered_within: Some("result"),
            answered,
            best_within: Some("options"),
        };
        Some(match rules {
            BodyRules::Embedding => of_route("input", "data"),
            BodyRules::Rerank => of_route("documents", "results"),
            BodyRules::Typed => match body.pointer("/input/kind")?.as_str()? {
                "text_batch" => typed("texts", "vectors"),
                "content_batch" => typed("items", "vectors"),
                "rerank" => typed("documents", "results"),
                "decision" => typed("questions", "answers"),
                _ => return None,
            },
            _ => return None,
        })
    }

    /// Whether the results are ordered from best to worst.
    fn ranked(&self) -> bool {
        self.answered == "results"
    }
}

fn within<'a>(value: &'a mut Value, name: Option<&str>) -> Option<&'a mut Map<String, Value>> {
    match name {
        Some(name) => value.get_mut(name)?.as_object_mut(),
        None => value.as_object_mut(),
    }
}

/// A request whose texts can be given to a runtime in parts. It is kept as the
/// text it is sent as: parsed, a list of short texts takes many times the room.
pub(super) struct Batch {
    lists: Lists,
    /// What comes before the texts, up to the bracket that opens their list.
    head: Vec<u8>,
    /// The texts, with commas between them, and where each one ends.
    texts: Vec<u8>,
    ends: Vec<usize>,
    /// What comes after the texts: of the whole request, and of a part, which
    /// asks for all its results.
    tail: Vec<u8>,
    part_tail: Vec<u8>,
    /// How many of the best results are wanted.
    top_n: Option<usize>,
}

/// Why the parts gave no whole answer.
pub(super) enum Broken<Stop> {
    /// A part's own answer, which was not a success.
    Answer(Response),
    TooLarge,
    /// An answer that cannot be put together with the others.
    Unreadable,
    Stopped(Stop),
}

/// How the parts ended.
pub(super) struct Ran<Stop> {
    pub(super) answer: Result<Response, Broken<Stop>>,
    /// The usage that the parts reported.
    pub(super) usage: Map<String, Value>,
}

/// The rest of an object that has a field already.
fn rest_of(object: &Map<String, Value>) -> Vec<u8> {
    let mut text = json_text(object);
    if object.is_empty() {
        return b"}".to_vec();
    }
    text[0] = b',';
    text
}

fn json_text(value: &impl serde::Serialize) -> Vec<u8> {
    serde_json::to_vec(value).expect("JSON values are serializable")
}

impl Batch {
    /// `body` in parts, when its route has lists and it holds more than one
    /// text; then `body` is used up. `Err` is why the request is refused.
    pub(super) fn of(rules: BodyRules, body: &mut Value) -> Result<Option<Self>, String> {
        let Some(lists) = Lists::of(rules, body) else {
            return Ok(None);
        };
        let top_n = if lists.ranked() {
            let top_n = within(body, lists.best_within).and_then(|object| object.get("top_n"));
            match top_n {
                None | Some(Value::Null) => None,
                Some(top_n) => Some(
                    top_n
                        .as_u64()
                        .and_then(|top_n| usize::try_from(top_n).ok())
                        .filter(|top_n| *top_n > 0)
                        .ok_or("\"top_n\" must be a whole number of at least 1")?,
                ),
            }
        } else {
            None
        };
        let list = within(body, lists.asked_within).and_then(|object| object.get(lists.asked));
        let (open, close) = match list {
            // A list of numbers is one text, as tokens.
            Some(Value::Array(texts)) if texts.len() > 1 && !texts.iter().any(Value::is_number) => {
                ('[', ']')
            }
            Some(Value::Object(texts)) if texts.len() > 1 => ('{', '}'),
            _ => return Ok(None),
        };
        let Some(list) =
            within(body, lists.asked_within).and_then(|object| object.remove(lists.asked))
        else {
            return Ok(None);
        };
        let mut texts = Vec::new();
        let mut ends = Vec::new();
        let mut add = |text: &[&[u8]]| {
            if !texts.is_empty() {
                texts.push(b',');
            }
            for piece in text {
                texts.extend_from_slice(piece);
            }
            ends.push(texts.len());
        };
        match &list {
            Value::Array(list) => list.iter().for_each(|text| add(&[&json_text(text)])),
            Value::Object(list) => list
                .iter()
                .for_each(|(name, text)| add(&[&json_text(name), b":", &json_text(text)])),
            _ => {}
        }
        drop(list);
        let tail_of = |body: &mut Value| {
            let mut tail = vec![close as u8];
            if let Some(name) = lists.asked_within {
                let inner = body.as_object_mut().and_then(|body| body.remove(name));
                tail.extend(rest_of(
                    inner
                        .as_ref()
                        .and_then(Value::as_object)
                        .unwrap_or(&Map::new()),
                ));
                tail.extend(rest_of(body.as_object().unwrap_or(&Map::new())));
                if let (Some(inner), Some(body)) = (inner, body.as_object_mut()) {
                    body.insert(name.into(), inner);
                }
            } else {
                tail.extend(rest_of(body.as_object().unwrap_or(&Map::new())));
            }
            tail
        };
        let tail = tail_of(body);
        if lists.ranked() {
            if let Some(object) = within(body, lists.best_within) {
                object.remove("top_n");
            }
        }
        let part_tail = tail_of(body);
        let mut head = "{".to_owned();
        if let Some(name) = lists.asked_within {
            head.push_str(&format!("\"{name}\":{{"));
        }
        head.push_str(&format!("\"{}\":{open}", lists.asked));
        Ok(Some(Self {
            lists,
            head: head.into_bytes(),
            texts,
            ends,
            tail,
            part_tail,
            top_n,
        }))
    }

    /// The whole request.
    pub(super) fn whole(self) -> Bytes {
        [self.head, self.texts, self.tail].concat().into()
    }

    /// The request for `count` texts after the first `done`.
    fn part(&self, done: usize, count: usize) -> Bytes {
        // After the comma that follows the text before.
        let start = done.checked_sub(1).map_or(0, |last| self.ends[last] + 1);
        let texts = &self.texts[start..self.ends[done + count - 1]];
        [&self.head, texts, &self.part_tail].concat().into()
    }

    /// Run every part with `run` and put the answers together, as one
    /// request would have been answered. When `stop` resolves, no other part
    /// is begun.
    pub(super) async fn run<Run, Answer, Stop>(
        self,
        turns: &Arc<Turns>,
        first: Turn,
        stop: Pin<&mut impl Future<Output = Stop>>,
        run: Run,
    ) -> Ran<Stop>
    where
        Run: Fn(Bytes) -> Answer,
        Answer: Future<Output = Response>,
    {
        let mut usage = Map::new();
        let answer = self.run_parts(turns, first, stop, run, &mut usage).await;
        Ran { answer, usage }
    }

    async fn run_parts<Run, Answer, Stop>(
        self,
        turns: &Arc<Turns>,
        first: Turn,
        mut stop: Pin<&mut impl Future<Output = Stop>>,
        run: Run,
        usage: &mut Map<String, Value>,
    ) -> Result<Response, Broken<Stop>>
    where
        Run: Fn(Bytes) -> Answer,
        Answer: Future<Output = Response>,
    {
        let mut whole: Option<Value> = None;
        let mut list = Vec::new();
        let mut map = Map::new();
        let mut tokens = Map::new();
        let mut bytes = 0;
        let mut done = 0;
        let mut turn = Some(first);
        while done < self.ends.len() {
            let first = match turn.take() {
                Some(turn) => turn,
                None => tokio::select! {
                    biased;
                    why = stop.as_mut() => return Err(Broken::Stopped(why)),
                    turn = turns.take() => turn,
                },
            };
            let mut held = vec![first];
            while held.len() < self.ends.len() - done {
                match turns.try_take() {
                    Some(turn) => held.push(turn),
                    None => break,
                }
            }
            let response = run(self.part(done, held.len())).await;
            if response.status() != StatusCode::OK {
                return Err(Broken::Answer(if done == 0 {
                    response
                } else {
                    after_others(response, done).await
                }));
            }
            let read = axum::body::to_bytes(response.into_body(), MAX_ANSWER_BYTES - bytes)
                .await
                .map_err(|_| Broken::TooLarge)?;
            bytes += read.len();
            let mut answer: Value =
                serde_json::from_slice(&read).map_err(|_| Broken::Unreadable)?;
            if let Some(Value::Object(used)) = answer.get("usage") {
                add(usage, used);
            }
            let results =
                within(&mut answer, self.lists.answered_within).ok_or(Broken::Unreadable)?;
            if let Some(count) = results.get("input_tokens") {
                add(
                    &mut tokens,
                    &Map::from_iter([("input_tokens".to_owned(), count.clone())]),
                );
            }
            match results.remove(self.lists.answered) {
                Some(Value::Array(mut items)) => {
                    for item in &mut items {
                        let index = item.get("index").and_then(Value::as_u64);
                        if let Some(index) = index {
                            item["index"] = json!(index + done as u64);
                        }
                    }
                    list.append(&mut items);
                }
                Some(Value::Object(mut items)) => map.append(&mut items),
                _ => return Err(Broken::Unreadable),
            }
            whole.get_or_insert(answer);
            done += held.len();
        }
        if self.lists.ranked() {
            let score = |item: &Value| {
                let score = item.get("relevance_score").and_then(Value::as_f64);
                score.unwrap_or(f64::MIN)
            };
            list.sort_by(|a, b| score(b).total_cmp(&score(a)));
            list.truncate(self.top_n.unwrap_or(usize::MAX));
        }
        let mut whole = whole.ok_or(Broken::Unreadable)?;
        if let (Some(object), false) = (whole.as_object_mut(), usage.is_empty()) {
            object.insert("usage".into(), usage.clone().into());
        }
        let results = within(&mut whole, self.lists.answered_within).ok_or(Broken::Unreadable)?;
        results.append(&mut tokens);
        let answers = if map.is_empty() {
            Value::Array(list)
        } else {
            Value::Object(map)
        };
        results.insert(self.lists.answered.into(), answers);
        Ok(Json(whole).into_response())
    }
}

/// The error of a later part, as one of the whole request: the parts before it
/// were run, and it counts its texts from its own first.
async fn after_others(response: Response, done: usize) -> Response {
    let (mut parts, body) = response.into_parts();
    let read = axum::body::to_bytes(body, MAX_ANSWER_BYTES).await;
    let read = read.unwrap_or_default();
    let Ok(mut answer) = serde_json::from_slice::<Value>(&read) else {
        return Response::from_parts(parts, read.into());
    };
    if let Some(error) = answer.get_mut("error").and_then(Value::as_object_mut) {
        if let Some(outcome) = error.get_mut("outcome") {
            *outcome = json!("unknown");
        }
        if let Some(Value::String(message)) = error.get_mut("message") {
            message.push_str(&format!(
                " (the first {done} of the list were run; this counts from the one after them)"
            ));
        }
    }
    parts.headers.remove(axum::http::header::CONTENT_LENGTH);
    Response::from_parts(parts, answer.to_string().into())
}

/// Add the counts of one part's `usage` to those before.
fn add(total: &mut Map<String, Value>, used: &Map<String, Value>) {
    for (name, value) in used {
        match (total.get_mut(name), value) {
            (Some(Value::Object(total)), Value::Object(used)) => add(total, used),
            (Some(total), value) => {
                if let (Some(a), Some(b)) = (total.as_u64(), value.as_u64()) {
                    *total = json!(a.saturating_add(b));
                }
            }
            (None, value) => {
                total.insert(name.clone(), value.clone());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    async fn json_of(response: Response) -> Value {
        let body = axum::body::to_bytes(response.into_body(), usize::MAX).await;
        serde_json::from_slice(&body.unwrap()).unwrap()
    }

    fn batch(rules: BodyRules, body: &Value) -> Option<Batch> {
        Batch::of(rules, &mut body.clone()).unwrap()
    }

    /// Run `body` on a runtime with four slots that answers each part with
    /// `answer`, and return the answer and the parts.
    async fn run(
        rules: BodyRules,
        body: Value,
        answer: impl Fn(&Value) -> Value,
    ) -> (Value, Vec<Value>) {
        assert_eq!(
            serde_json::from_slice::<Value>(&batch(rules, &body).unwrap().whole()).unwrap(),
            body
        );
        let turns = Arc::new(Turns::default());
        turns.set_capacity(Some(4), true);
        let parts = Mutex::new(Vec::new());
        let first = turns.take().await;
        let ran = batch(rules, &body)
            .unwrap()
            .run(
                &turns,
                first,
                std::pin::pin!(std::future::pending::<()>()),
                |part| {
                    let part: Value = serde_json::from_slice(&part).unwrap();
                    let answer = answer(&part);
                    parts.lock().unwrap().push(part);
                    async move { Json(answer).into_response() }
                },
            )
            .await;
        let Ok(answer) = ran.answer else {
            panic!("no answer")
        };
        // Every turn is given back.
        let all: Vec<_> = std::iter::from_fn(|| turns.try_take()).collect();
        assert_eq!(all.len(), 3);
        (json_of(answer).await, parts.into_inner().unwrap())
    }

    fn length(text: &Value) -> usize {
        text.as_str().unwrap().len()
    }

    /// Scores each text by its length.
    fn scored(texts: &Value) -> Vec<Value> {
        let texts = texts.as_array().unwrap().iter().enumerate();
        texts
            .map(|(index, text)| {
                json!({"index": index, "embedding": [length(text)],
                    "relevance_score": length(text)})
            })
            .collect()
    }

    #[tokio::test]
    async fn a_list_is_answered_in_order_and_leaves_a_slot_free() {
        let input: Vec<_> = (1..=8).map(|n| "a".repeat(n)).collect();
        let body = json!({"model": "m", "input": input, "dimensions": 4});
        let (answer, parts) = run(BodyRules::Embedding, body, |part| {
            assert_eq!(
                (&part["model"], &part["dimensions"]),
                (&json!("m"), &json!(4))
            );
            json!({"object": "list", "model": "m", "data": scored(&part["input"]),
                "usage": {"prompt_tokens": part["input"].as_array().unwrap().len(),
                    "prompt_tokens_details": {"cached_tokens": 1}}})
        })
        .await;
        let sizes: Vec<_> = parts
            .iter()
            .map(|part| part["input"].as_array().unwrap().len())
            .collect();
        assert_eq!(sizes, [3, 3, 2]);
        let data = answer["data"].as_array().unwrap();
        assert_eq!(data.len(), 8);
        for (n, item) in data.iter().enumerate() {
            assert_eq!(item["index"], n);
            assert_eq!(item["embedding"][0], n + 1);
        }
        assert_eq!(answer["object"], "list");
        assert_eq!(
            answer["usage"],
            json!({"prompt_tokens": 8, "prompt_tokens_details": {"cached_tokens": 3}})
        );
    }

    #[tokio::test]
    async fn the_best_documents_of_all_parts_are_returned() {
        let documents = ["aa", "a", "aaaa", "aaa", "aaaaa"];
        let indexes = |results: &Value| -> Vec<u64> {
            let results = results.as_array().unwrap().iter();
            results
                .map(|item| item["index"].as_u64().unwrap())
                .collect()
        };
        let body = json!({"model": "m", "query": "q", "documents": documents, "top_n": 2});
        let (answer, _) = run(BodyRules::Rerank, body, |part| {
            assert!(part.get("top_n").is_none());
            json!({"results": scored(&part["documents"])})
        })
        .await;
        assert_eq!(indexes(&answer["results"]), [4, 2]);
        let body = json!({"model": "m", "options": {"kind": "rerank", "top_n": 3},
            "input": {"kind": "rerank", "query": "q", "documents": documents}});
        let (answer, _) = run(BodyRules::Typed, body, |part| {
            assert_eq!(part["options"], json!({"kind": "rerank"}));
            assert_eq!(part["input"]["query"], "q");
            json!({"request_id": "r", "result": {"kind": "relevance_scores",
                "input_tokens": 5, "results": scored(&part["input"]["documents"])}})
        })
        .await;
        assert_eq!(indexes(&answer["result"]["results"]), [4, 2, 3]);
        assert_eq!(answer["result"]["input_tokens"], 10);
        assert_eq!(answer["result"]["kind"], "relevance_scores");
        assert_eq!(answer["request_id"], "r");
    }

    #[tokio::test]
    async fn typed_texts_and_questions_are_given_in_parts_too() {
        let body = json!({"model": "m",
            "input": {"kind": "text_batch", "texts": ["a", "aa", "aaa", "\u{1f600}\",["]}});
        let (answer, parts) = run(BodyRules::Typed, body, |part| {
            let texts = part["input"]["texts"].as_array().unwrap();
            json!({"result": {"kind": "embeddings",
                "vectors": texts.iter().map(|text| [length(text)]).collect::<Vec<_>>()}})
        })
        .await;
        assert_eq!(answer["result"]["vectors"], json!([[1], [2], [3], [7]]));
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[1]["input"]["kind"], "text_batch");
        let questions = json!({"a": {"type": "noul"}, "b": 1, "c": 2, "d": 3});
        let body = json!({"input": {"kind": "decision", "state": [1], "questions": questions}});
        let (answer, parts) = run(BodyRules::Typed, body, |part| {
            assert_eq!(part["input"]["state"], json!([1]));
            json!({"result": {"kind": "decisions", "answers": part["input"]["questions"]}})
        })
        .await;
        assert_eq!(answer["result"]["answers"], questions);
        assert_eq!(parts.len(), 2);
    }

    #[tokio::test]
    async fn nothing_more_is_run_once_the_caller_is_gone() {
        let turns = Arc::new(Turns::default());
        let (gone, mut left) = tokio::sync::watch::channel(false);
        let stop = std::pin::pin!(async move {
            let _ = left.wait_for(|left| *left).await;
        });
        let runs = Mutex::new(0);
        let first = turns.take().await;
        let ran = batch(
            BodyRules::Embedding,
            &json!({"input": ["a", "b", "c", "d"]}),
        )
        .unwrap()
        .run(&turns, first, stop, |_| {
            *runs.lock().unwrap() += 1;
            gone.send_replace(*runs.lock().unwrap() == 2);
            async {
                Json(json!({"data": [{"index": 0}], "usage": {"prompt_tokens": 3}})).into_response()
            }
        })
        .await;
        assert!(matches!(ran.answer, Err(Broken::Stopped(()))));
        assert_eq!(*runs.lock().unwrap(), 2);
        // What ran is still told.
        assert_eq!(ran.usage["prompt_tokens"], 6);
        assert!(turns.try_take().is_some());
    }

    #[tokio::test]
    async fn an_error_of_a_later_part_says_that_others_ran() {
        let error = json!({"error": {"code": "invalid_request", "outcome": "not_admitted",
            "message": "input.texts[0] must not be blank"}});
        for (wrong, outcome) in [("a", "not_admitted"), ("c", "unknown")] {
            let turns = Arc::new(Turns::default());
            let first = turns.take().await;
            let stop = std::pin::pin!(std::future::pending::<()>());
            let ran = batch(BodyRules::Embedding, &json!({"input": ["a", "b", "c"]}))
                .unwrap()
                .run(&turns, first, stop, |part| {
                    let part: Value = serde_json::from_slice(&part).unwrap();
                    let answer = if part["input"][0] == wrong {
                        (StatusCode::BAD_REQUEST, Json(error.clone())).into_response()
                    } else {
                        Json(json!({"data": [{"index": 0}]})).into_response()
                    };
                    async { answer }
                })
                .await;
            let Err(Broken::Answer(answer)) = ran.answer else {
                panic!("no refusal")
            };
            assert_eq!(answer.status(), StatusCode::BAD_REQUEST);
            let answer = json_of(answer).await;
            assert_eq!(answer["error"]["outcome"], outcome);
            let message = answer["error"]["message"].as_str().unwrap();
            assert_eq!(message.contains("the first 2 of the list"), wrong == "c");
        }
    }

    #[test]
    fn one_text_goes_as_it_is_and_a_wrong_count_is_refused() {
        for (rules, body) in [
            (BodyRules::Embedding, json!({"input": "a"})),
            (BodyRules::Embedding, json!({"input": ["a"]})),
            (BodyRules::Embedding, json!({"input": [1, 2, 3]})),
            (BodyRules::Rerank, json!({"documents": ["a"], "top_n": 1})),
            (
                BodyRules::Typed,
                json!({"input": {"kind": "text", "text": "a"}}),
            ),
            (BodyRules::Typed, json!({"input": {"kind": "text_batch"}})),
            (BodyRules::Typed, json!([])),
            (BodyRules::Chat, json!({"input": ["a", "b"]})),
        ] {
            let mut same = body.clone();
            assert!(Batch::of(rules, &mut same).unwrap().is_none(), "{body}");
            assert_eq!(same, body);
        }
        assert!(batch(BodyRules::Embedding, &json!({"input": [[1], [2]]})).is_some());
        for top_n in [json!(0), json!(-1), json!("2"), json!(true), json!(1.5)] {
            for (rules, mut body) in [
                (
                    BodyRules::Rerank,
                    json!({"documents": ["a", "b"], "top_n": top_n}),
                ),
                (
                    BodyRules::Typed,
                    json!({"input": {"kind": "rerank", "documents": ["a", "b"]},
                        "options": {"top_n": top_n}}),
                ),
            ] {
                assert!(Batch::of(rules, &mut body).is_err(), "{body}");
            }
        }
    }
}
