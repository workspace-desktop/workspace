//! Both wire messages and tool arguments use objects with scalar leaves.
//! Reject duplicate keys before a JSON map can discard them. Serde also
//! accepts positional arrays for structs and null for optional fields.
//! Neither spelling is part of this protocol.

use serde::de::{DeserializeSeed, Error, MapAccess, Visitor};
use serde_json::{Map, Value};

pub(crate) fn object(json: &str) -> serde_json::Result<Map<String, Value>> {
    let mut de = serde_json::Deserializer::from_str(json);
    let Value::Object(map) = Field(4).deserialize(&mut de)? else {
        return Err(Error::custom("expected object"));
    };
    de.end()?;
    Ok(map)
}

// The deepest path is the envelope, the body, config and microphone.
struct Field(u8);

impl<'de> DeserializeSeed<'de> for Field {
    type Value = Value;

    fn deserialize<D: serde::Deserializer<'de>>(self, de: D) -> Result<Value, D::Error> {
        de.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for Field {
    type Value = Value;

    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("object, string, unsigned integer or boolean")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut input: A) -> Result<Value, A::Error> {
        let depth = self
            .0
            .checked_sub(1)
            .ok_or_else(|| Error::custom("too deep"))?;
        let mut map = Map::new();
        while let Some(key) = input.next_key::<String>()? {
            if map.contains_key(&key) {
                return Err(Error::custom("duplicate key"));
            }
            // Serde accepts an object as an alternative spelling for an
            // enum string. Only these fields can hold an object.
            let child = match key.as_str() {
                "body" | "config" | "microphone" | "arguments" | "stay" | "named" | "follow"
                | "open" => Field(depth),
                _ => Field(0),
            };
            map.insert(key, input.next_value_seed(child)?);
        }
        Ok(Value::Object(map))
    }

    fn visit_bool<E>(self, v: bool) -> Result<Value, E> {
        Ok(v.into())
    }

    fn visit_u64<E>(self, v: u64) -> Result<Value, E> {
        Ok(v.into())
    }

    fn visit_str<E>(self, v: &str) -> Result<Value, E> {
        Ok(v.into())
    }
}
