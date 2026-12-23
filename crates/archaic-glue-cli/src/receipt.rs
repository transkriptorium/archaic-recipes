//! What the builder gives with a program, so that the publisher takes nothing else: signed with a key only the two have.
use crate::compile::hex;
use crate::program::Signature;
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

/// Seconds a receipt is good for.
const GOOD_FOR: u64 = 3600;

pub struct Key(Vec<u8>);

impl Key {
    pub fn read(path: &Path) -> Result<Self, String> {
        let key = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
        match key.trim_ascii() {
            k if k.len() < 32 => Err(format!("{}: a key has 32 bytes or more", path.display())),
            k => Ok(Self(k.into())),
        }
    }

    fn mac(&self, says: &str) -> Hmac<Sha256> {
        let mut m = Hmac::<Sha256>::new_from_slice(&self.0).expect("any length is good");
        m.update(says.as_bytes());
        m
    }
}

/// What it says of one program.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Facts {
    pub signature: Signature,
    pub fingerprint: String,
    /// As in `Built`.
    pub lock: String,
    pub compiler: String,
    pub sha256: String,
    /// Seconds since 1970.
    pub at: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Receipt {
    /// `Facts` as the JSON that is signed.
    says: String,
    mac: String,
}

pub fn now() -> u64 {
    let t = SystemTime::now().duration_since(UNIX_EPOCH);
    t.map_or(0, |d| d.as_secs())
}

fn unhex(s: &str) -> Option<Vec<u8>> {
    let pairs = (0..s.len()).step_by(2);
    pairs
        .map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok())
        .collect()
}

impl Receipt {
    pub fn write(key: &Key, facts: &Facts) -> Self {
        let says = serde_json::to_string(facts).expect("plain data");
        let mac = hex(key.mac(&says).finalize().into_bytes());
        Self { says, mac }
    }

    /// The facts, if the key signed them within the last hour. Whether they are those of a program is for `Facts::are_of`.
    pub fn read(&self, key: &Key, now: u64) -> Result<Facts, &'static str> {
        let mac = unhex(&self.mac).ok_or("the receipt can't be read")?;
        let good = key.mac(&self.says).verify_slice(&mac);
        good.map_err(|_| "the receipt is not the builder's")?;
        let f: Facts = serde_json::from_str(&self.says).map_err(|_| "the receipt can't be read")?;
        // two machines' clocks may differ a little
        if now > f.at + GOOD_FOR || f.at > now + 60 {
            return Err("the receipt is older than an hour: build it again");
        }
        Ok(f)
    }
}

impl Facts {
    pub fn are_of(&self, program: &[u8]) -> Result<(), &'static str> {
        match hex(Sha256::digest(program)) == self.sha256 {
            true => Ok(()),
            false => Err("the program is not the one of the receipt"),
        }
    }
}

/// A receipt as the value of a header.
pub fn encode(r: &Receipt) -> String {
    hex(serde_json::to_vec(r).expect("plain data"))
}

pub fn decode(header: &str) -> Option<Receipt> {
    serde_json::from_slice(&unhex(header)?).ok()
}
