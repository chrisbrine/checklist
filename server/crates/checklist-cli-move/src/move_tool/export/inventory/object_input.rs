use super::super::sqlite::{Database, Rows};
use super::{Descriptor, MAX_ENTRIES, MAX_EXPANDED_BYTES, Object, items};
use serde::de::{self, DeserializeSeed, MapAccess, SeqAccess, Visitor};
use std::fmt;

// A Swift descriptor can name many records that share the same physical path.
// Stage each reference as its own row, even inside a single input descriptor.
pub(super) struct ObjectRows<'a> {
    pub(super) db: &'a Database<'a>,
    pub(super) compact: bool,
}

impl<'de> DeserializeSeed<'de> for ObjectRows<'_> {
    type Value = ();

    fn deserialize<D: de::Deserializer<'de>>(self, input: D) -> std::result::Result<(), D::Error> {
        input.deserialize_seq(self)
    }
}

impl<'de> Visitor<'de> for ObjectRows<'_> {
    type Value = ();

    fn expecting(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str("the Swift snapshot object array")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> std::result::Result<(), A::Error> {
        let mut object = self
            .db
            .query("INSERT INTO object_input VALUES (?1,?2)")
            .map_err(de::Error::custom)?;
        let mut authority = self
            .db
            .query("INSERT INTO authority_input VALUES (?1,?2,?3)")
            .map_err(de::Error::custom)?;
        let mut id = 0;
        let mut item = ObjectEntry {
            id,
            authority: &mut authority,
            compact: self.compact,
        };
        while let Some(value) = seq.next_element_seed(&mut item)? {
            if id == MAX_ENTRIES as i64 {
                return Err(de::Error::custom("managed objects exceed their bound"));
            }
            object.bind_integer(1, id).map_err(de::Error::custom)?;
            object.bind(2, &value).map_err(de::Error::custom)?;
            object.run().map_err(de::Error::custom)?;
            id += 1;
            item.id = id;
        }
        Ok(())
    }
}

struct ObjectEntry<'a, 'db> {
    id: i64,
    authority: &'a mut Rows<'db>,
    compact: bool,
}

impl ObjectEntry<'_, '_> {
    fn read_plain_authorities<'de, A: MapAccess<'de>>(
        &mut self,
        map: &mut A,
    ) -> std::result::Result<(), A::Error> {
        map.next_value_seed(items(MAX_EXPANDED_BYTES, |ordinal, authority: String| {
            self.authority.bind_integer(1, self.id)?;
            self.authority.bind_integer(2, ordinal)?;
            self.authority.bind(3, &authority)?;
            self.authority.run()
        }))
    }
}

impl<'de> DeserializeSeed<'de> for &mut ObjectEntry<'_, '_> {
    type Value = String;

    fn deserialize<D: de::Deserializer<'de>>(
        self,
        input: D,
    ) -> std::result::Result<String, D::Error> {
        if self.compact {
            input.deserialize_seq(self)
        } else {
            input.deserialize_map(self)
        }
    }
}

impl<'de> Visitor<'de> for &mut ObjectEntry<'_, '_> {
    type Value = String;

    fn expecting(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str("a Swift managed object entry")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> std::result::Result<String, A::Error> {
        let mut fields = [0_i64; 7];
        for field in &mut fields {
            *field = seq
                .next_element()?
                .ok_or_else(|| de::Error::custom("invalid compact object row"))?;
        }
        let mut ordinal = 0;
        while let Some(authority) = seq.next_element::<i64>()? {
            self.authority
                .bind_integer(1, self.id)
                .map_err(de::Error::custom)?;
            self.authority
                .bind_integer(2, ordinal)
                .map_err(de::Error::custom)?;
            self.authority
                .bind_integer(3, authority)
                .map_err(de::Error::custom)?;
            self.authority.run().map_err(de::Error::custom)?;
            ordinal += 1;
        }
        serde_json::to_string(&fields).map_err(de::Error::custom)
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> std::result::Result<String, A::Error> {
        let mut descriptor = None;
        let mut sha256 = None;
        let mut size = None;
        while let Some(key) = map.next_key::<String>()? {
            match key.as_str() {
                "descriptor" if descriptor.is_none() => {
                    descriptor = Some(map.next_value_seed(PlainDescriptor(self))?)
                }
                "sha256" if sha256.is_none() => sha256 = Some(map.next_value()?),
                "size" if size.is_none() => size = Some(map.next_value()?),
                _ => return Err(de::Error::custom("unexpected Swift managed object field")),
            }
        }
        let object = Object {
            descriptor: descriptor.ok_or_else(|| de::Error::missing_field("descriptor"))?,
            sha256: sha256.ok_or_else(|| de::Error::missing_field("sha256"))?,
            size: size.ok_or_else(|| de::Error::missing_field("size"))?,
        };
        serde_json::to_string(&object).map_err(de::Error::custom)
    }
}

struct PlainDescriptor<'a, 'entry, 'db>(&'a mut ObjectEntry<'entry, 'db>);

impl<'de> DeserializeSeed<'de> for PlainDescriptor<'_, '_, '_> {
    type Value = Descriptor;

    fn deserialize<D: de::Deserializer<'de>>(
        self,
        input: D,
    ) -> std::result::Result<Descriptor, D::Error> {
        input.deserialize_map(self)
    }
}

impl<'de> Visitor<'de> for PlainDescriptor<'_, '_, '_> {
    type Value = Descriptor;

    fn expecting(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str("a Swift managed object descriptor")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> std::result::Result<Descriptor, A::Error> {
        let mut descriptor = Descriptor {
            relative_path: String::new(),
            kind: String::new(),
            expected_sha256: None,
            expected_size: None,
            executable: false,
            link_target: None,
        };
        let mut seen = 0_u8;
        while let Some(key) = map.next_key::<String>()? {
            let bit = match key.as_str() {
                "relativePath" => 1,
                "kind" => 2,
                "executable" => 4,
                "authorities" => 8,
                "expectedSHA256" => 16,
                "expectedSize" => 32,
                "linkTarget" => 64,
                _ => return Err(de::Error::custom("unknown managed object descriptor field")),
            };
            if seen & bit != 0 {
                return Err(de::Error::custom(
                    "duplicate managed object descriptor field",
                ));
            }
            seen |= bit;
            match bit {
                1 => descriptor.relative_path = map.next_value()?,
                2 => descriptor.kind = map.next_value()?,
                4 => descriptor.executable = map.next_value()?,
                8 => self.0.read_plain_authorities(&mut map)?,
                16 => descriptor.expected_sha256 = map.next_value()?,
                32 => descriptor.expected_size = map.next_value()?,
                64 => descriptor.link_target = map.next_value()?,
                _ => unreachable!("descriptor keys are enumerated"),
            }
        }
        if seen & 15 != 15 {
            return Err(de::Error::custom("missing managed object descriptor field"));
        }
        Ok(descriptor)
    }
}
