use std::fmt;
use std::str::FromStr;

/// Fixed-size representation of a full git SHA (20 bytes).
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct FullSha([u8; 20]);

impl FullSha {
    /// Create from raw 20 bytes without validation.
    pub fn from_bytes_unchecked(bytes: [u8; 20]) -> Self {
        FullSha(bytes)
    }

    /// Return the raw bytes.
    pub fn as_bytes(&self) -> &[u8; 20] {
        &self.0
    }

    /// Return a lower-case hex string representation.
    pub fn to_hex_string(&self) -> String {
        let mut s = String::with_capacity(40);
        for b in &self.0 {
            use std::fmt::Write;
            write!(s, "{:02x}", b).unwrap();
        }
        s
    }

    /// Check whether the hex form starts with the given prefix (case-insensitive).
    /// Check whether this SHA matches the given hex prefix by comparing nibbles
    /// directly, avoiding allocation of the full hex string.
    ///
    /// Returns Err if `prefix` contains non-hex characters or is longer than 40.
    pub fn matches_prefix_nibbles(&self, prefix: &str) -> Result<bool, String> {
        let p = prefix.trim();
        if p.len() > 40 {
            return Err(format!("prefix too long: {}", p.len()));
        }

        for (i, ch) in p.chars().enumerate() {
            let val = ch.to_digit(16).ok_or_else(|| format!("invalid hex char: {}", ch))? as u8;
            let byte = self.0[i / 2];
            let nib = if (i % 2) == 0 { byte >> 4 } else { byte & 0x0f };
            if nib != val {
                return Ok(false);
            }
        }

        Ok(true)
    }
}

impl fmt::Display for FullSha {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_hex_string())
    }
}

impl fmt::Debug for FullSha {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("FullSha").field(&self.to_hex_string()).finish()
    }
}

impl FromStr for FullSha {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let s = s.trim();
        if s.len() != 40 || !s.chars().all(|c| c.is_ascii_hexdigit()) {
            return Err(format!("invalid full sha: '{}', expected 40 hex chars", s));
        }

        let mut bytes = [0u8; 20];
        for i in 0..20 {
            let hi = u8::from_str_radix(&s[2*i..2*i+2], 16).map_err(|e| e.to_string())?;
            bytes[i] = hi;
        }
        Ok(FullSha(bytes))
    }
}

impl From<[u8;20]> for FullSha {
    fn from(b: [u8;20]) -> Self { FullSha(b) }
}
