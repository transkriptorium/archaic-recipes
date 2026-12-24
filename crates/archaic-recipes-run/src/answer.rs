//! How much of a service's answer is read. A server that never stops would fill the memory of the host, and with it that of all other runs.
use serde_json::Value as Json;

/// What a service may answer when nothing else is said. The largest honest answer that was measured is 0.75 MB: PERO's of a page with 539 lines, with its
/// probabilities. A sheet of a newspaper with 3,000 lines would have some 4 MB.
pub const ANSWER_MAX: usize = 64 << 20;

/// So many times its size may an answer take as values. The page above takes 15 times its size, `[0,0,0,...` forty times and `[{},{},...` far more.
const GROWS: usize = 8;

/// The limit of one service.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Limit {
    /// What an error calls the service.
    pub service: String,
    /// Bytes, unpacked.
    pub most: usize,
}

impl Default for Limit {
    fn default() -> Self {
        Limit {
            service: "service".into(),
            most: ANSWER_MAX,
        }
    }
}

fn mib(n: usize) -> String {
    match n % (1 << 20) {
        0 => format!("{} MiB", n >> 20),
        _ => format!("{n} bytes"),
    }
}

impl Limit {
    fn too_large(&self) -> (String, bool) {
        let Limit { service, most } = self;
        let e = format!("the answer of `{service}` is larger than {}", mib(*most));
        (e, false)
    }

    /// The body, and no more than the limit of it, whatever the server says of its length. An error says whether another try could bring another answer.
    pub(crate) async fn read(&self, mut r: reqwest::Response) -> Result<Vec<u8>, (String, bool)> {
        if r.content_length().is_some_and(|n| n > self.most as u64) {
            return Err(self.too_large());
        }
        let mut out = vec![];
        while let Some(c) = r
            .chunk()
            .await
            .map_err(|e| (format!("bad response body: {e}"), true))?
        {
            if out.len() + c.len() > self.most {
                return Err(self.too_large());
            }
            out.extend_from_slice(&c);
        }
        Ok(out)
    }

    /// Whether the values in this answer fit into memory, asked before they are made.
    pub(crate) fn fits(&self, body: &[u8]) -> Result<(), (String, bool)> {
        let most = self.most.saturating_mul(GROWS);
        match weight(body) > most {
            true => {
                let (s, most) = (&self.service, mib(most));
                let e = format!("the answer of `{s}` would take more than {most} of memory");
                Err((e, false))
            }
            false => Ok(()),
        }
    }

    pub(crate) fn json(&self, body: &[u8]) -> Result<Json, (String, bool)> {
        self.fits(body)?;
        serde_json::from_slice(body).map_err(|e| (format!("bad response body: {e}"), true))
    }
}

/// About how many bytes this takes as values, and never far too few: a value is 32 and stands in a list that has grown to twice of what it needs, and the first
/// name of an object makes room for eleven. Commas in texts count too.
fn weight(body: &[u8]) -> usize {
    let of = |b: &u8| match b {
        b',' | b'[' => 64,
        b'{' => 640,
        _ => 0,
    };
    body.len() + body.iter().map(of).sum::<usize>()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_a_text_takes_as_values_is_told_from_the_text() {
        let l = Limit {
            service: "s".into(),
            most: 1 << 20,
        };
        let list = |of: &str, n: usize| format!("[{}{of}]", format!("{of},").repeat(n));
        // 8 MiB are the most
        assert!(l.json(list("0", 100_000).as_bytes()).is_ok());
        for bomb in [list("0", 150_000), list("{}", 15_000), list("[]", 80_000)] {
            assert!(bomb.len() < 1 << 20);
            let e = l.json(bomb.as_bytes()).unwrap_err();
            assert_eq!(
                e.0,
                "the answer of `s` would take more than 8 MiB of memory"
            );
        }
        // a long text is one value
        let text = format!("\"{}\"", "a".repeat(1 << 20));
        assert!(l.json(text.as_bytes()).is_ok());
    }
}
