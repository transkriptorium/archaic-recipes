//! The chat seam of the model-using transforms: a request the OpenAI-compatible server understands, built as the Python `ServiceLLM._one` does.
use base64::{Engine, engine::general_purpose::STANDARD};
use image::{ImageEncoder, RgbImage, codecs::png};
use serde_json::{Value, json};

#[derive(Clone, PartialEq)]
pub enum Part {
    Text(String),
    Image(RgbImage),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    System,
    User,
    Assistant,
}

/// The Python passes send plain strings for system and assistant turns and part lists for the user turn that carries a crop.
#[derive(Clone, PartialEq)]
pub enum Content {
    Text(String),
    Parts(Vec<Part>),
}

#[derive(Clone, PartialEq)]
pub struct Msg {
    pub role: Role,
    pub content: Content,
}

/// Equal requests get equal answers (temperature 0), which is what lets a prefetched reply stand in for a call.
#[derive(Clone, PartialEq)]
pub struct ChatRequest {
    pub messages: Vec<Msg>,
    pub max_tokens: u32,
    pub regex: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ChatReply {
    pub text: String,
    pub token_ids: Vec<u32>,
    pub logprobs: Vec<Option<f64>>,
    pub finish_reason: Option<String>,
    pub prompt_tokens: u64,
}

pub trait ChatClient: Send + Sync {
    fn chat_many(&self, reqs: &[ChatRequest]) -> Vec<Result<ChatReply, String>>;

    /// `chat_many` with a scheduling priority (vLLM: lower is served first). Clients without one ignore it.
    fn chat_many_priority(
        &self,
        reqs: &[ChatRequest],
        _priority: Option<i64>,
    ) -> Vec<Result<ChatReply, String>> {
        self.chat_many(reqs)
    }

    fn chat(&self, r: &ChatRequest) -> Result<ChatReply, String> {
        self.chat_many(std::slice::from_ref(r)).remove(0)
    }

    /// Whole chat-completions bodies, sent as given but for `model` (the node's model) and `priority`; each reply comes back as the server's JSON.
    fn chat_raw_many(&self, bodies: &[Value]) -> Vec<Result<Value, String>> {
        bodies
            .iter()
            .map(|_| Err("this chat client sends no raw requests".into()))
            .collect()
    }

    /// `chat_raw_many` with a scheduling priority, as `chat_many_priority`.
    fn chat_raw_many_priority(
        &self,
        bodies: &[Value],
        _priority: Option<i64>,
    ) -> Vec<Result<Value, String>> {
        self.chat_raw_many(bodies)
    }

    fn chat_raw(&self, body: &Value) -> Result<Value, String> {
        self.chat_raw_many(std::slice::from_ref(body)).remove(0)
    }
}

impl Part {
    fn to_json(&self) -> Value {
        match self {
            Part::Text(t) => json!({"type": "text", "text": t}),
            Part::Image(im) => {
                let mut png = vec![];
                // Lossless, so the compression level only costs size; fast keeps the encode cheap.
                png::PngEncoder::new_with_quality(
                    &mut png,
                    png::CompressionType::Fast,
                    png::FilterType::Adaptive,
                )
                .write_image(im, im.width(), im.height(), image::ExtendedColorType::Rgb8)
                .expect("encoding into a Vec cannot fail");
                let url = format!("data:image/png;base64,{}", STANDARD.encode(png));
                json!({"type": "image_url", "image_url": {"url": url}})
            }
        }
    }
}

impl ChatRequest {
    /// The body `ServiceLLM._one` posts.
    pub fn to_body(&self, model: &str) -> Value {
        let messages = self
            .messages
            .iter()
            .map(|m| {
                let role = match m.role {
                    Role::System => "system",
                    Role::User => "user",
                    Role::Assistant => "assistant",
                };
                let content = match &m.content {
                    Content::Text(t) => json!(t),
                    Content::Parts(ps) => ps.iter().map(Part::to_json).collect(),
                };
                json!({"role": role, "content": content})
            })
            .collect::<Vec<_>>();
        let mut body = json!({
            "model": model, "messages": messages, "temperature": 0.0, "max_tokens": self.max_tokens,
            "n": 1, "logprobs": true, "top_logprobs": 0, "return_tokens_as_token_ids": true,
        });
        if let Some(r) = self.regex.as_ref().filter(|r| !r.is_empty()) {
            body["structured_outputs"] = json!({"regex": r});
        }
        body
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_regex_is_omitted() {
        let mut r = ChatRequest {
            messages: vec![],
            max_tokens: 1,
            regex: Some(String::new()),
        };
        assert!(r.to_body("m").get("structured_outputs").is_none());
        r.regex = Some("a".into());
        assert_eq!(r.to_body("m")["structured_outputs"]["regex"], "a");
    }
}
