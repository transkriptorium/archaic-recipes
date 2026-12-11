//! The Qwen tokenizer's incremental decode, as the Python passes use it.
use std::path::Path;
use tokenizers::Tokenizer;

/// Token ids to the text piece each one adds to the decoded answer.
pub trait Pieces: Send + Sync {
    fn pieces(&self, ids: &[u32]) -> Result<Vec<String>, String>;
}

/// `cur[len(prev):]` of successive `decode(ids[..=n], skip_special_tokens=True)`, lengths in characters.
pub struct QwenPieces(Tokenizer);

impl QwenPieces {
    pub fn from_file(path: &Path) -> Result<Self, String> {
        Tokenizer::from_file(path)
            .map(Self)
            .map_err(|e| format!("tokenizer {}: {e}", path.display()))
    }
}

impl Pieces for QwenPieces {
    fn pieces(&self, ids: &[u32]) -> Result<Vec<String>, String> {
        // `decode` drops ids it does not know without a word, which would shift every later piece
        if let Some(id) = ids.iter().find(|&&i| self.0.id_to_token(i).is_none()) {
            return Err(format!(
                "token id {id} is not in the tokenizer's vocabulary"
            ));
        }
        let mut prev = 0;
        (1..=ids.len())
            .map(|n| {
                let cur = self
                    .0
                    .decode(&ids[..n], true)
                    .map_err(|e| format!("tokenizer decode: {e}"))?;
                let len = cur.chars().count();
                let piece = cur.chars().skip(prev).collect();
                prev = len;
                Ok(piece)
            })
            .collect()
    }
}

/// Test double: the pieces recorded from the Python tokenizer, answered in call order.
pub struct ReplayPieces(std::sync::Mutex<std::collections::VecDeque<Vec<String>>>);

impl ReplayPieces {
    pub fn new(recorded: Vec<Vec<String>>) -> Self {
        Self(std::sync::Mutex::new(recorded.into()))
    }
}

impl Pieces for ReplayPieces {
    fn pieces(&self, ids: &[u32]) -> Result<Vec<String>, String> {
        let p = self
            .0
            .lock()
            .unwrap()
            .pop_front()
            .expect("recorded pieces exhausted");
        assert_eq!(
            p.len(),
            ids.len(),
            "recorded pieces do not match the token ids"
        );
        Ok(p)
    }
}
