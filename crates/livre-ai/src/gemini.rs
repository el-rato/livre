//! The Gemini API provider: Google's `streamGenerateContent` over plain HTTP
//! (there is no official Rust SDK), answers arriving as server-sent events.

use std::cell::RefCell;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::{AiError, AiProvider, Answer, Feature, Level, Prompt};

const BASE: &str = "https://generativelanguage.googleapis.com/v1beta/models";

const HELIUM: &str = "gemini-helium";
const FLASH: &str = "gemini-3.8-flash";
/// The longest silence once an answer has begun.
const SILENCE: Duration = Duration::from_secs(60);
/// How long a model whose requests for the day are gone is left alone.
const REST: Duration = Duration::from_secs(30 * 60);

/// The model for `feature`, then the one that steps in when it is slow, busy
/// or used up. Each has its own daily limit, so together they last twice as
/// long. Helium can answer almost without thinking first, which suits the
/// small questions.
pub(crate) fn models(feature: Feature) -> [&'static str; 2] {
    match feature {
        Feature::Recap => [FLASH, HELIUM],
        _ => [HELIUM, FLASH],
    }
}

/// How long to wait for the first words: less if there is another model to ask.
fn patience(feature: Feature, last: bool) -> Duration {
    Duration::from_secs(match (feature, last) {
        (Feature::Recap, false) => 45,
        (Feature::Recap, true) => 120,
        (_, false) => 15,
        (_, true) => 45,
    })
}

/// Whether another model may do better.
fn other_may_help(err: &AiError) -> bool {
    matches!(
        err,
        AiError::Timeout | AiError::RateLimited | AiError::DayUsedUp | AiError::Other(_)
    )
}

pub struct Gemini {
    /// Models that are out of requests for the day, and since when.
    resting: RefCell<Vec<(&'static str, Instant)>>,
    base: String,
    client: reqwest::Client,
    key: reqwest::header::HeaderValue,
    rt: tokio::runtime::Runtime,
}

impl Gemini {
    pub fn new(api_key: &str) -> Result<Gemini, AiError> {
        crate::init_tls();
        let mut key =
            reqwest::header::HeaderValue::from_str(api_key.trim()).map_err(|_| AiError::BadKey)?;
        key.set_sensitive(true); // never in logs
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| AiError::Other(e.to_string()))?;
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(15))
            .read_timeout(Duration::from_secs(125))
            .build()
            .map_err(|e| AiError::Other(e.to_string()))?;
        Ok(Gemini {
            resting: RefCell::default(),
            base: BASE.to_string(),
            client,
            key,
            rt,
        })
    }

    fn is_resting(&self, model: &str) -> bool {
        let mut resting = self.resting.borrow_mut();
        resting.retain(|(_, since)| since.elapsed() < REST);
        resting.iter().any(|(m, _)| *m == model)
    }

    /// Ask the first model that isn't used up; if it doesn't answer, the other.
    async fn ask_either(
        &self,
        prompt: &Prompt,
        on_text: &mut dyn FnMut(&str) -> bool,
    ) -> Result<Answer, AiError> {
        let mut models = models(prompt.feature).to_vec();
        models.retain(|m| !self.is_resting(m));
        let mut failed = AiError::DayUsedUp;
        for (i, model) in models.iter().enumerate() {
            let patience = patience(prompt.feature, i + 1 == models.len());
            let mut begun = false;
            let answer = self
                .stream(prompt, model, patience, &mut |text| {
                    begun = true;
                    on_text(text)
                })
                .await;
            let err = match answer {
                Ok(answer) => return Ok(answer),
                Err(err) => err,
            };
            if matches!(err, AiError::DayUsedUp) {
                self.resting.borrow_mut().push((model, Instant::now()));
            }
            tracing::info!(model, %err, "gemini model gave no answer");
            // Half an answer is on screen: another would be added to it.
            if begun || !other_may_help(&err) {
                return Err(err);
            }
            failed = err;
        }
        Err(failed)
    }

    async fn stream(
        &self,
        prompt: &Prompt,
        model: &str,
        patience: Duration,
        on_text: &mut dyn FnMut(&str) -> bool,
    ) -> Result<Answer, AiError> {
        let give_up = tokio::time::Instant::now() + patience;
        let request = self
            .client
            .post(format!(
                "{}/{model}:streamGenerateContent?alt=sse",
                self.base
            ))
            .header("x-goog-api-key", self.key.clone())
            .header("content-type", "application/json")
            .body(request(prompt, model).to_string())
            .send();
        let mut response = tokio::time::timeout_at(give_up, request)
            .await
            .map_err(|_| AiError::Timeout)?
            .map_err(transport_error)?;
        let status = response.status().as_u16();
        if status != 200 {
            let body = response.bytes().await.unwrap_or_default();
            return Err(api_error(status, &body));
        }
        let mut events = Events::default();
        let mut reply = Reply::default();
        loop {
            // No limit on the whole: a long answer that keeps coming is fine.
            let until = if reply.text.is_empty() {
                give_up
            } else {
                tokio::time::Instant::now() + SILENCE
            };
            let Some(chunk) = tokio::time::timeout_at(until, response.chunk())
                .await
                .map_err(|_| AiError::Timeout)?
                .map_err(transport_error)?
            else {
                break;
            };
            for data in events.push(&chunk) {
                let text = reply.event(&data)?;
                if !text.is_empty() && !on_text(&text) {
                    return Err(AiError::Cancelled);
                }
            }
        }
        reply.finish(model)
    }
}

impl AiProvider for Gemini {
    fn ask(
        &self,
        prompt: &Prompt,
        on_text: &mut dyn FnMut(&str) -> bool,
    ) -> Result<Answer, AiError> {
        self.rt.block_on(self.ask_either(prompt, on_text))
    }
}

fn request(prompt: &Prompt, model: &str) -> Value {
    let thinking = match prompt.feature {
        // 3.8 Flash refuses MINIMAL.
        Feature::Word | Feature::Sentence | Feature::Explain(Level::Simpler) if model == HELIUM => {
            "MINIMAL"
        }
        _ => "LOW",
    };
    json!({
        "systemInstruction": { "parts": [{ "text": prompt.system }] },
        "contents": [{ "role": "user", "parts": [{ "text": prompt.user }] }],
        "generationConfig": {
            "maxOutputTokens": prompt.max_tokens(),
            "thinkingConfig": { "thinkingLevel": thinking },
        },
    })
}

/// Splits a byte stream into the `data:` payloads of server-sent events.
#[derive(Default)]
struct Events {
    buffer: Vec<u8>,
}

impl Events {
    fn push(&mut self, chunk: &[u8]) -> Vec<String> {
        self.buffer.extend_from_slice(chunk);
        let mut out = Vec::new();
        while let Some(end) = self.buffer.iter().position(|&b| b == b'\n') {
            let line: Vec<u8> = self.buffer.drain(..=end).collect();
            // Whole lines only, so a split character never gets here.
            let line = String::from_utf8_lossy(&line);
            if let Some(data) = line.trim_end().strip_prefix("data:") {
                out.push(data.trim_start().to_string());
            }
        }
        out
    }
}

/// The answer so far.
#[derive(Default)]
struct Reply {
    text: String,
    finish: Option<String>,
    input_tokens: u64,
    output_tokens: u64,
}

impl Reply {
    /// Take in one event; returns the new text in it.
    fn event(&mut self, data: &str) -> Result<String, AiError> {
        let v: Value = serde_json::from_str(data)
            .map_err(|e| AiError::Other(format!("unreadable answer ({e})")))?;
        if v.get("error").is_some() {
            return Err(api_error(200, data.as_bytes()));
        }
        if let Some(reason) = v["promptFeedback"]["blockReason"].as_str() {
            tracing::info!(reason, "gemini blocked the prompt");
            return Err(AiError::Refused);
        }
        let usage = &v["usageMetadata"];
        let count = |name: &str| usage[name].as_u64();
        if let Some(n) = count("promptTokenCount") {
            self.input_tokens = n;
        }
        if let Some(n) = count("candidatesTokenCount") {
            self.output_tokens = n + count("thoughtsTokenCount").unwrap_or(0);
        }
        let candidate = &v["candidates"][0];
        if let Some(reason) = candidate["finishReason"].as_str() {
            self.finish = Some(reason.to_string());
        }
        let text: String = candidate["content"]["parts"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|p| p["thought"].as_bool() != Some(true))
            .filter_map(|p| p["text"].as_str())
            .collect();
        self.text.push_str(&text);
        Ok(text)
    }

    fn finish(self, model: &str) -> Result<Answer, AiError> {
        match self.finish.as_deref() {
            Some("STOP" | "MAX_TOKENS") if !self.text.trim().is_empty() => Ok(Answer {
                text: self.text.trim().to_string(),
                model: model.to_string(),
                input_tokens: self.input_tokens,
                output_tokens: self.output_tokens,
            }),
            Some("STOP" | "MAX_TOKENS") => Err(AiError::Other("the answer was empty".into())),
            Some(
                reason @ ("SAFETY" | "RECITATION" | "BLOCKLIST" | "PROHIBITED_CONTENT" | "SPII"),
            ) => {
                tracing::info!(reason, "gemini refused");
                Err(AiError::Refused)
            }
            other => {
                tracing::warn!(reason = ?other, "gemini stopped early");
                Err(AiError::Other("the answer was cut short".into()))
            }
        }
    }
}

fn api_error(http: u16, body: &[u8]) -> AiError {
    let v: Value = serde_json::from_slice(body).unwrap_or_default();
    // Some errors come wrapped in a list.
    let error = if v.is_array() {
        &v[0]["error"]
    } else {
        &v["error"]
    };
    let message = error["message"].as_str().unwrap_or("no details given");
    let code = error["code"].as_u64().map_or(http, |c| c as u16);
    let bad_key = error["details"].as_array().into_iter().flatten().any(|d| {
        d["reason"]
            .as_str()
            .is_some_and(|r| r.starts_with("API_KEY_"))
    });
    // Limits are per minute or per day; the violated quota's name tells.
    let day_used_up = error["details"].as_array().into_iter().flatten().any(|d| {
        d["violations"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|v| v["quotaId"].as_str().is_some_and(|q| q.contains("PerDay")))
    });
    tracing::warn!(code, message, "gemini call failed");
    match code {
        _ if bad_key => AiError::BadKey,
        401 | 403 => AiError::BadKey,
        402 => AiError::NoCredit,
        429 if day_used_up => AiError::DayUsedUp,
        429 | 503 => AiError::RateLimited,
        504 => AiError::Timeout,
        _ => AiError::Other(message.to_string()),
    }
}

fn transport_error(err: reqwest::Error) -> AiError {
    let err = err.without_url();
    tracing::warn!(%err, "gemini connection failed");
    if err.is_timeout() {
        AiError::Timeout
    } else {
        AiError::Offline
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::PromptInput;

    fn prompt(feature: Feature) -> Prompt {
        Prompt::new(
            feature,
            &PromptInput {
                selection: "sanguine".into(),
                context: "She was not sanguine.".into(),
                ..Default::default()
            },
        )
    }

    #[test]
    fn request_body() {
        let v = request(&prompt(Feature::Word), HELIUM);
        assert!(
            v["contents"][0]["parts"][0]["text"]
                .as_str()
                .unwrap()
                .ends_with("Word: sanguine")
        );
        assert_eq!(
            v["generationConfig"]["thinkingConfig"]["thinkingLevel"],
            "MINIMAL"
        );
        let level = |feature, model| {
            request(&prompt(feature), model)["generationConfig"]["thinkingConfig"]["thinkingLevel"]
                .clone()
        };
        assert_eq!(level(Feature::Word, FLASH), "LOW");
        assert_eq!(level(Feature::Recap, HELIUM), "LOW");
        assert!(v["systemInstruction"]["parts"][0]["text"].is_string());
    }

    #[test]
    fn events_survive_any_split() {
        let stream = "data: {\"a\":\"é\"}\r\n\r\n: comment\ndata: {\"b\":1}\n\n".as_bytes();
        for size in 1..stream.len() {
            let mut events = Events::default();
            let got: Vec<String> = stream.chunks(size).flat_map(|c| events.push(c)).collect();
            assert_eq!(got, ["{\"a\":\"é\"}", "{\"b\":1}"], "chunks of {size}");
        }
    }

    #[test]
    fn answer_without_the_thoughts() {
        let mut r = Reply::default();
        let first = r
            .event(r#"{"candidates":[{"content":{"parts":[{"text":"hmm","thought":true},{"text":"Here, "}]}}]}"#)
            .unwrap();
        assert_eq!(first, "Here, ");
        r.event(
            r#"{"candidates":[{"content":{"parts":[{"text":"hopeful."}]},"finishReason":"STOP"}],
                "usageMetadata":{"promptTokenCount":90,"candidatesTokenCount":12,"thoughtsTokenCount":30}}"#,
        )
        .unwrap();
        let a = r.finish("m").unwrap();
        assert_eq!(a.text, "Here, hopeful.");
        assert_eq!((a.input_tokens, a.output_tokens), (90, 42));
    }

    #[test]
    fn refusals_and_cut_answers() {
        let blocked = Reply::default().event(r#"{"promptFeedback":{"blockReason":"SAFETY"}}"#);
        assert!(matches!(blocked, Err(AiError::Refused)));
        let end = |reason: Option<&str>, text: &str| {
            Reply {
                text: text.into(),
                finish: reason.map(String::from),
                ..Default::default()
            }
            .finish("m")
        };
        assert!(matches!(end(Some("SAFETY"), "a"), Err(AiError::Refused)));
        assert!(matches!(end(None, "half an ans"), Err(AiError::Other(_))));
        assert!(matches!(end(Some("STOP"), " "), Err(AiError::Other(_))));
        assert!(end(Some("MAX_TOKENS"), "long").is_ok());
    }

    #[test]
    fn errors() {
        // As the API really answers a made-up key.
        let bad =
            br#"[{"error":{"code":400,"message":"API key not valid.","status":"INVALID_ARGUMENT",
            "details":[{"reason":"API_KEY_INVALID"}]}}]"#;
        assert!(matches!(api_error(400, bad), AiError::BadKey));
        assert!(matches!(api_error(429, b"{}"), AiError::RateLimited));
        assert!(matches!(api_error(500, b"<html>"), AiError::Other(_)));
        let day = br#"{"error":{"code":429,"details":[{"violations":[
            {"quotaId":"GenerateRequestsPerDayPerProjectPerModel-FreeTier"}]}]}}"#;
        assert!(matches!(api_error(429, day), AiError::DayUsedUp));
    }

    #[test]
    fn each_question_has_a_second_model() {
        for feature in [Feature::Word, Feature::Sentence, Feature::Recap] {
            let [first, second] = models(feature);
            assert_ne!(first, second);
            assert!(patience(feature, false) < patience(feature, true));
        }
        assert!(other_may_help(&AiError::Timeout));
        assert!(!other_may_help(&AiError::BadKey));
        assert!(!other_may_help(&AiError::Cancelled));
    }

    /// A stand-in for Google: Helium has no requests left, Flash answers.
    #[test]
    fn the_second_model_steps_in() {
        use std::io::{Read, Write};
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = server.local_addr().unwrap();
        let asked = std::thread::spawn(move || {
            let mut asked = Vec::new();
            for _ in 0..3 {
                let (mut s, _) = server.accept().unwrap();
                let mut head = [0; 8192];
                let n = s.read(&mut head).unwrap();
                let line = String::from_utf8_lossy(&head[..n]);
                let model = if line.lines().next().unwrap().contains(HELIUM) {
                    HELIUM
                } else {
                    FLASH
                };
                asked.push(model);
                let (status, body) = if model == HELIUM {
                    (
                        "429 Too Many Requests",
                        r#"{"error":{"code":429,"details":[{"violations":[{"quotaId":"PerDay"}]}]}}"#,
                    )
                } else {
                    (
                        "200 OK",
                        "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"Hopeful.\"}]},\"finishReason\":\"STOP\"}]}\n\n",
                    )
                };
                write!(
                    s,
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .unwrap();
            }
            asked
        });
        let mut g = Gemini::new("k").unwrap();
        g.base = format!("http://{address}");
        let mut shown = String::new();
        let mut ask = || {
            g.ask(&prompt(Feature::Word), &mut |t| {
                shown.push_str(t);
                true
            })
            .unwrap()
        };
        assert_eq!(ask().model, FLASH);
        // The used-up model isn't asked again.
        assert_eq!(ask().text, "Hopeful.");
        assert_eq!(shown, "Hopeful.Hopeful.");
        assert_eq!(asked.join().unwrap(), [HELIUM, FLASH, FLASH]);
    }

    #[test]
    fn a_used_up_model_rests() {
        let g = Gemini::new("k").unwrap();
        g.resting.borrow_mut().push((HELIUM, Instant::now()));
        assert!(g.is_resting(HELIUM) && !g.is_resting(FLASH));
        g.resting.borrow_mut().push((FLASH, Instant::now()));
        // Nobody left: said at once, without asking.
        let err = g.ask(&prompt(Feature::Word), &mut |_| true);
        assert!(matches!(err, Err(AiError::DayUsedUp)));
    }

    /// `cargo test -p livre-ai -- --ignored`: needs the internet, not a key.
    #[test]
    #[ignore = "talks to Google"]
    fn a_made_up_key_is_rejected() {
        let g = Gemini::new("not-a-real-key").unwrap();
        let err = g
            .ask(&prompt(Feature::Word), &mut |_| true)
            .expect_err("no such key");
        assert!(matches!(err, AiError::BadKey), "{err:?}");
    }
}
