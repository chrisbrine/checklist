//! Single-pass guarded JSON deserializer enforcing finite numbers, reserved-key
//! rejection, and optional object-key uniqueness without double parsing.

use super::{
    JsonKey, NUMBER_MARKER, ObjectKey, RAW_VALUE_MARKER, StrCow, Syntax, deserialize_cow,
    finite_number,
};
use serde::{
    Deserialize, Deserializer,
    de::{
        DeserializeSeed, EnumAccess, Error, MapAccess, SeqAccess, VariantAccess, Visitor,
        value::BorrowedStrDeserializer,
    },
};
use std::{borrow::Cow, collections::BTreeSet, fmt, marker::PhantomData};

pub(super) fn decode_guarded<'de, T: Deserialize<'de>, const UNIQUE: bool>(
    input: &'de [u8],
) -> serde_json::Result<T> {
    let mut de = serde_json::Deserializer::from_slice(input);
    let value = T::deserialize(GuardedDeserializer::<_, UNIQUE>(&mut de))?;
    de.end()?;
    Ok(value)
}

struct GuardedDeserializer<D, const UNIQUE: bool>(D);

macro_rules! forward_de {
    ($($method:ident($($arg:ident: $ty:ty),*)),* $(,)?) => {
        $(fn $method<V: Visitor<'de>>(self, $($arg: $ty,)* v: V) -> Result<V::Value, Self::Error> {
            self.0.$method($($arg,)* GuardedVisitor::<V, UNIQUE>(v))
        })*
    };
}

macro_rules! forward_visit {
    ($($method:ident($($arg:ident: $ty:ty),*)),* $(,)?) => {
        $(fn $method<E: Error>(self, $($arg: $ty),*) -> Result<Self::Value, E> {
            self.0.$method($($arg),*)
        })*
    };
}

impl<'de, D: Deserializer<'de>, const UNIQUE: bool> Deserializer<'de>
    for GuardedDeserializer<D, UNIQUE>
{
    type Error = D::Error;

    forward_de!(
        deserialize_any(),
        deserialize_bool(),
        deserialize_i8(),
        deserialize_i16(),
        deserialize_i32(),
        deserialize_i64(),
        deserialize_i128(),
        deserialize_u8(),
        deserialize_u16(),
        deserialize_u32(),
        deserialize_u64(),
        deserialize_u128(),
        deserialize_f32(),
        deserialize_f64(),
        deserialize_char(),
        deserialize_str(),
        deserialize_string(),
        deserialize_bytes(),
        deserialize_byte_buf(),
        deserialize_option(),
        deserialize_unit(),
        deserialize_seq(),
        deserialize_map(),
        deserialize_identifier(),
        deserialize_unit_struct(n: &'static str),
        deserialize_tuple(len: usize),
        deserialize_tuple_struct(n: &'static str, len: usize),
        deserialize_struct(n: &'static str, f: &'static [&'static str]),
        deserialize_enum(n: &'static str, vs: &'static [&'static str]),
    );

    fn deserialize_newtype_struct<V: Visitor<'de>>(
        self,
        n: &'static str,
        v: V,
    ) -> Result<V::Value, Self::Error> {
        if n == RAW_VALUE_MARKER {
            return self
                .0
                .deserialize_newtype_struct(n, RawGuardVisitor::<V, UNIQUE>(v));
        }
        self.0
            .deserialize_newtype_struct(n, GuardedVisitor::<V, UNIQUE>(v))
    }

    fn deserialize_ignored_any<V: Visitor<'de>>(self, v: V) -> Result<V::Value, Self::Error> {
        Syntax::<UNIQUE>::deserialize(self.0)?;
        v.visit_unit()
    }

    fn is_human_readable(&self) -> bool {
        self.0.is_human_readable()
    }
}

struct GuardedVisitor<V, const UNIQUE: bool>(V);

impl<'de, V: Visitor<'de>, const UNIQUE: bool> Visitor<'de> for GuardedVisitor<V, UNIQUE> {
    type Value = V::Value;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.expecting(f)
    }

    forward_visit!(
        visit_bool(v: bool),
        visit_i64(v: i64),
        visit_i128(v: i128),
        visit_u64(v: u64),
        visit_u128(v: u128),
        visit_char(v: char),
        visit_str(v: &str),
        visit_borrowed_str(v: &'de str),
        visit_string(v: String),
        visit_bytes(v: &[u8]),
        visit_borrowed_bytes(v: &'de [u8]),
        visit_byte_buf(v: Vec<u8>),
        visit_none(),
        visit_unit(),
    );

    fn visit_f64<E: Error>(self, v: f64) -> Result<Self::Value, E> {
        if !v.is_finite() {
            return Err(E::custom("number out of range"));
        }
        self.0.visit_f64(v)
    }

    fn visit_some<D: Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
        self.0.visit_some(GuardedDeserializer::<D, UNIQUE>(d))
    }

    fn visit_newtype_struct<D: Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
        self.0
            .visit_newtype_struct(GuardedDeserializer::<D, UNIQUE>(d))
    }

    fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
        self.0.visit_seq(GuardedSeqAccess::<A, UNIQUE>(seq))
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        match map.next_key::<JsonKey<'de>>()? {
            Some(JsonKey::Number) => {
                let StrCow(token) = map.next_value::<StrCow<'de>>()?;
                finite_number::<A::Error>(&token)?;
                self.0
                    .visit_map(MarkerMap(Some(NUMBER_MARKER), Some(token), PhantomData))
            }
            Some(JsonKey::Object(first)) => self
                .0
                .visit_map(GuardedMapAccess::<A, UNIQUE>::new(map, first)),
            None => self.0.visit_map(MarkerMap(None, None, PhantomData)),
        }
    }

    fn visit_enum<A: EnumAccess<'de>>(self, data: A) -> Result<Self::Value, A::Error> {
        self.0.visit_enum(GuardedEnumAccess::<A, UNIQUE>(data))
    }
}

struct GuardedSeed<S, const UNIQUE: bool>(S);

impl<'de, S: DeserializeSeed<'de>, const UNIQUE: bool> DeserializeSeed<'de>
    for GuardedSeed<S, UNIQUE>
{
    type Value = S::Value;
    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
        self.0.deserialize(GuardedDeserializer::<D, UNIQUE>(d))
    }
}

struct GuardedSeqAccess<A, const UNIQUE: bool>(A);

impl<'de, A: SeqAccess<'de>, const UNIQUE: bool> SeqAccess<'de> for GuardedSeqAccess<A, UNIQUE> {
    type Error = A::Error;
    fn next_element_seed<T: DeserializeSeed<'de>>(
        &mut self,
        seed: T,
    ) -> Result<Option<T::Value>, Self::Error> {
        self.0.next_element_seed(GuardedSeed::<T, UNIQUE>(seed))
    }
}

struct GuardedMapAccess<'de, A, const UNIQUE: bool> {
    map: A,
    first: Option<Cow<'de, str>>,
    keys: BTreeSet<Cow<'de, str>>,
}

impl<'de, A: MapAccess<'de>, const UNIQUE: bool> GuardedMapAccess<'de, A, UNIQUE> {
    fn new(map: A, first: Cow<'de, str>) -> Self {
        let mut keys = BTreeSet::new();
        if UNIQUE {
            keys.insert(first.clone());
        }
        Self {
            map,
            first: Some(first),
            keys,
        }
    }

    fn take_next_key(&mut self) -> Result<Option<Cow<'de, str>>, A::Error> {
        if let Some(first) = self.first.take() {
            return Ok(Some(first));
        }
        let Some(ObjectKey(key)) = self.map.next_key::<ObjectKey<'de>>()? else {
            return Ok(None);
        };
        if UNIQUE && !self.keys.insert(key.clone()) {
            return Err(A::Error::custom("duplicate JSON object key"));
        }
        Ok(Some(key))
    }
}

impl<'de, A: MapAccess<'de>, const UNIQUE: bool> MapAccess<'de>
    for GuardedMapAccess<'de, A, UNIQUE>
{
    type Error = A::Error;
    fn next_key_seed<K: DeserializeSeed<'de>>(
        &mut self,
        seed: K,
    ) -> Result<Option<K::Value>, Self::Error> {
        self.take_next_key()?
            .map(|key| deserialize_cow(seed, key))
            .transpose()
    }
    fn next_value_seed<V: DeserializeSeed<'de>>(
        &mut self,
        seed: V,
    ) -> Result<V::Value, Self::Error> {
        self.map.next_value_seed(GuardedSeed::<V, UNIQUE>(seed))
    }
}

struct GuardedEnumAccess<A, const UNIQUE: bool>(A);

impl<'de, A: EnumAccess<'de>, const UNIQUE: bool> EnumAccess<'de> for GuardedEnumAccess<A, UNIQUE> {
    type Error = A::Error;
    type Variant = GuardedVariantAccess<A::Variant, UNIQUE>;
    fn variant_seed<V: DeserializeSeed<'de>>(
        self,
        seed: V,
    ) -> Result<(V::Value, Self::Variant), Self::Error> {
        let (val, variant) = self.0.variant_seed(GuardedSeed::<V, UNIQUE>(seed))?;
        Ok((val, GuardedVariantAccess(variant)))
    }
}

struct GuardedVariantAccess<A, const UNIQUE: bool>(A);

impl<'de, A: VariantAccess<'de>, const UNIQUE: bool> VariantAccess<'de>
    for GuardedVariantAccess<A, UNIQUE>
{
    type Error = A::Error;
    fn unit_variant(self) -> Result<(), Self::Error> {
        self.0.unit_variant()
    }
    fn newtype_variant_seed<T: DeserializeSeed<'de>>(
        self,
        seed: T,
    ) -> Result<T::Value, Self::Error> {
        self.0.newtype_variant_seed(GuardedSeed::<T, UNIQUE>(seed))
    }
    fn tuple_variant<V: Visitor<'de>>(self, len: usize, v: V) -> Result<V::Value, Self::Error> {
        self.0.tuple_variant(len, GuardedVisitor::<V, UNIQUE>(v))
    }
    fn struct_variant<V: Visitor<'de>>(
        self,
        f: &'static [&'static str],
        v: V,
    ) -> Result<V::Value, Self::Error> {
        self.0.struct_variant(f, GuardedVisitor::<V, UNIQUE>(v))
    }
}

struct RawGuardVisitor<V, const UNIQUE: bool>(V);

impl<'de, V: Visitor<'de>, const UNIQUE: bool> Visitor<'de> for RawGuardVisitor<V, UNIQUE> {
    type Value = V::Value;
    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.expecting(f)
    }
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let StrCow(marker) = map
            .next_key::<StrCow<'de>>()?
            .ok_or_else(|| A::Error::custom("missing raw value marker"))?;
        if marker != RAW_VALUE_MARKER {
            return Err(A::Error::custom("invalid raw value marker"));
        }
        let StrCow(raw) = map.next_value::<StrCow<'de>>()?;
        serde_json::from_str::<Syntax<UNIQUE>>(&raw).map_err(A::Error::custom)?;
        self.0
            .visit_map(MarkerMap(Some(RAW_VALUE_MARKER), Some(raw), PhantomData))
    }
}

struct MarkerMap<'de, E>(Option<&'static str>, Option<Cow<'de, str>>, PhantomData<E>);

impl<'de, E: Error> MapAccess<'de> for MarkerMap<'de, E> {
    type Error = E;
    fn next_key_seed<K: DeserializeSeed<'de>>(
        &mut self,
        seed: K,
    ) -> Result<Option<K::Value>, Self::Error> {
        self.0
            .take()
            .map(|m| seed.deserialize(BorrowedStrDeserializer::<E>::new(m)))
            .transpose()
    }
    fn next_value_seed<V: DeserializeSeed<'de>>(
        &mut self,
        seed: V,
    ) -> Result<V::Value, Self::Error> {
        let value = self
            .1
            .take()
            .ok_or_else(|| E::custom("missing marker value"))?;
        deserialize_cow(seed, value)
    }
}
