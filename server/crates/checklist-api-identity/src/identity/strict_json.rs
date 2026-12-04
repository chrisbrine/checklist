use serde::{
    Deserialize, Deserializer,
    de::{DeserializeSeed, Error, MapAccess, SeqAccess, Visitor},
};
use serde_json::{Map, Number, Value};

pub struct StrictJson(pub Value);

impl<'de> Deserialize<'de> for StrictJson {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        UniqueValue { depth: 0 }.deserialize(deserializer)
    }
}

struct UniqueValue {
    depth: usize,
}

impl<'de> DeserializeSeed<'de> for UniqueValue {
    type Value = StrictJson;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_any(self)
    }
}

impl UniqueValue {
    fn nested<E: Error>(&self) -> Result<Self, E> {
        if self.depth >= crate::base::limits::JSON_DEPTH {
            return Err(E::custom("JSON depth limit"));
        }
        Ok(Self {
            depth: self.depth + 1,
        })
    }
}

impl<'de> Visitor<'de> for UniqueValue {
    type Value = StrictJson;

    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("JSON with unique object keys")
    }

    fn visit_unit<E: Error>(self) -> Result<Self::Value, E> {
        Ok(StrictJson(Value::Null))
    }

    fn visit_bool<E: Error>(self, value: bool) -> Result<Self::Value, E> {
        Ok(StrictJson(Value::Bool(value)))
    }

    fn visit_i64<E: Error>(self, value: i64) -> Result<Self::Value, E> {
        Ok(StrictJson(Value::Number(value.into())))
    }

    fn visit_u64<E: Error>(self, value: u64) -> Result<Self::Value, E> {
        Ok(StrictJson(Value::Number(value.into())))
    }

    fn visit_f64<E: Error>(self, value: f64) -> Result<Self::Value, E> {
        Number::from_f64(value)
            .map(|number| StrictJson(Value::Number(number)))
            .ok_or_else(|| E::custom("invalid number"))
    }

    fn visit_str<E: Error>(self, value: &str) -> Result<Self::Value, E> {
        Ok(StrictJson(Value::String(value.to_owned())))
    }

    fn visit_string<E: Error>(self, value: String) -> Result<Self::Value, E> {
        Ok(StrictJson(Value::String(value)))
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut values: A) -> Result<Self::Value, A::Error> {
        let nested = self.nested::<A::Error>()?;
        let mut result = Vec::new();
        while let Some(value) = values.next_element_seed(UniqueValue {
            depth: nested.depth,
        })? {
            result.push(value.0);
        }
        Ok(StrictJson(Value::Array(result)))
    }

    fn visit_map<A: MapAccess<'de>>(self, mut fields: A) -> Result<Self::Value, A::Error> {
        let nested = self.nested::<A::Error>()?;
        let mut result = Map::new();
        while let Some(key) = fields.next_key::<String>()? {
            insert_unique(&mut result, key, &mut fields, nested.depth)?;
        }
        Ok(StrictJson(Value::Object(result)))
    }
}

fn insert_unique<'de, A: MapAccess<'de>>(
    result: &mut Map<String, Value>,
    key: String,
    fields: &mut A,
    depth: usize,
) -> Result<(), A::Error> {
    if result.contains_key(&key) {
        return Err(A::Error::custom("duplicate object key"));
    }
    let value = fields.next_value_seed(UniqueValue { depth })?;
    result.insert(key, value.0);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::StrictJson;

    #[test]
    fn all_json_container_classes_obey_the_depth_boundary() {
        for mode in 0..3 {
            for depth in [64, 65] {
                let input = nested_json(mode, depth);
                assert_eq!(
                    serde_json::from_str::<StrictJson>(&input).is_ok(),
                    depth == 64
                );
            }
        }
    }

    fn nested_json(mode: usize, depth: usize) -> String {
        (0..depth).fold("0".to_owned(), |value, index| {
            if mode == 0 || (mode == 2 && index % 2 == 0) {
                format!("[{value}]")
            } else {
                format!("{{\"value\":{value}}}")
            }
        })
    }

    #[test]
    fn depth_check_preserves_unique_keys_and_string_escaping() {
        assert!(serde_json::from_str::<StrictJson>(r#"{"a":1,"\u0061":2}"#).is_err());
        let input = serde_json::to_string(&"[{\\\"".repeat(100)).expect("string fixture");
        assert!(serde_json::from_str::<StrictJson>(&input).is_ok());
    }
}
