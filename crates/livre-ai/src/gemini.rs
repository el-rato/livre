//! The Gemini API provider: Google's `streamGenerateContent` over plain HTTP
//! (there is no official Rust SDK), answers arriving as server-sent events.

use std::time::Duration;

use serde_json::{Value, json};

use crate::{AiError, AiProvider, Answer, Feature, Level, Prompt, Provider};

const BASE: &str = "https://generativelanguage.googleapis.com/v1beta/models";

pub struct Gemini {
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
            .read_timeout(Duration::from_secs(60))
            .timeout(Duration::from_secs(120))
            .build()
            .map_err(|e| AiError::Other(e.to_string()))?;
        Ok(Gemini { client, key, rt })
    }

    async fn stream(
        &self,
        prompt: &Prompt,
        on_text: &mut dyn FnMut(&str) -> bool,
    ) -> Result<Answer, AiError> {
        let model = Provider::Gemini.model(prompt.feature);
        let mut response = self
            .client
            .post(format!("{BASE}/{model}:streamGenerateContent?alt=sse"))
            .header("x-goog-api-key", self.key.clone())
            .header("content-type", "application/json")
            .body(request(prompt).to_string())
            .send()
            .await
            .map_err(transport_error)?;
        let status = response.status().as_u16();
        if status != 200 {
            let body = response.bytes().await.unwrap_or_default();
            return Err(api_error(status, &body));
        }
        let mut events = Events::default();
        let mut reply = Reply::default();
        while let Some(chunk) = response.chunk().await.map_err(transport_error)? {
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
        self.rt.block_on(self.stream(prompt, on_text))
    }
}

fn request(prompt: &Prompt) -> Value {
    let thinking = match prompt.feature {
        Feature::Word | Feature::Explain(Level::Simpler) => "LOW",
        Feature::Explain(_) | Feature::Sentence | Feature::Recap => "MEDIUM",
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
    tracing::warn!(code, message, "gemini call failed");
    match code {
        _ if bad_key => AiError::BadKey,
        401 | 403 => AiError::BadKey,
        402 => AiError::NoCredit,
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
        let v = request(&prompt(Feature::Word));
        assert!(
            v["contents"][0]["parts"][0]["text"]
                .as_str()
                .unwrap()
                .ends_with("Word: sanguine")
        );
        assert_eq!(
            v["generationConfig"]["thinkingConfig"]["thinkingLevel"],
            "LOW"
        );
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
