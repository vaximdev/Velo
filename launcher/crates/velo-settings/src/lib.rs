use anyhow::{Context, Result, anyhow, bail, ensure};
pub use semver;
pub use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::fmt;
use std::fmt::Formatter;
use std::result;
pub type Map<T> = BTreeMap<String, T>;
pub mod schema;
pub use schema::*;
pub fn digest(raw_bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(raw_bytes))
}
pub fn canonical<T: serde::Serialize>(t: &T) -> Result<Vec<u8>> {
    let mut vec = serde_json::to_vec(&serde_json::to_value(t)?)?;
    vec.push(b'\n');
    Ok(vec)
}
// Validate the raw stream before serde can collapse duplicate object keys.
struct Strict(u8);
impl<'de> serde::de::DeserializeSeed<'de> for Strict {
    type Value = ();
    fn deserialize<D: serde::Deserializer<'de>>(self, d: D) -> result::Result<(), D::Error> {
        d.deserialize_any(self)
    }
}
impl<'de> serde::de::Visitor<'de> for Strict {
    type Value = ();
    fn expecting(&self, formatter: &mut Formatter) -> fmt::Result {
        write!(formatter, "bounded JSON")
    }
    fn visit_map<A: serde::de::MapAccess<'de>>(self, mut a: A) -> result::Result<(), A::Error> {
        use serde::de::Error;
        if self.0 >= 32 {
            return Err(A::Error::custom("depth"));
        }
        let mut keys = BTreeSet::new();
        while let Some(k) = a.next_key::<String>()? {
            if !keys.insert(k) {
                return Err(A::Error::custom("duplicate key"));
            }
            a.next_value_seed(Strict(self.0 + 1))?
        }
        Ok(())
    }
    fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut a: A) -> result::Result<(), A::Error> {
        if self.0 >= 32 {
            return Err(serde::de::Error::custom("depth"));
        }
        while a.next_element_seed(Strict(self.0 + 1))?.is_some() {}
        Ok(())
    }
    fn visit_unit<E>(self) -> result::Result<(), E> {
        Ok(())
    }
    fn visit_str<E>(self, _: &str) -> result::Result<(), E> {
        Ok(())
    }
    fn visit_bool<E>(self, _: bool) -> result::Result<(), E> {
        Ok(())
    }
    fn visit_i64<E>(self, _: i64) -> result::Result<(), E> {
        Ok(())
    }
    fn visit_u64<E>(self, _: u64) -> result::Result<(), E> {
        Ok(())
    }
    fn visit_f64<E>(self, _: f64) -> result::Result<(), E> {
        Ok(())
    }
}
pub fn parse<T: serde::de::DeserializeOwned>(raw_bytes: &[u8]) -> Result<T> {
    use serde::de::DeserializeSeed;
    ensure!(raw_bytes.len() <= 4 << 20);
    Strict(0).deserialize(&mut serde_json::Deserializer::from_slice(raw_bytes))?;
    Ok(serde_json::from_slice(raw_bytes)?)
}
pub mod conflicts;
pub mod legacy;
pub mod pacing;
pub mod preset_io;
pub mod resolve;
pub mod restart;
pub mod store;
pub mod velo_config;
pub mod verdict;
