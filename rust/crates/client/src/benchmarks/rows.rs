//! Bounded readers for saved files. A file on the card can be damaged or
//! foreign, so everything kept in memory has a limit and going past one is an
//! error. Nothing is cut off silently.
use serde::de::{
    Deserialize, DeserializeSeed, Deserializer, Error, IgnoredAny, MapAccess, SeqAccess, Visitor,
};
use serde_json::{Map, Number, Value};
use std::{cell::Cell, fmt};

/// Twice the longest table this app records.
pub(super) const ROWS: usize = 32_768;
/// Values in one small section, such as `stats`. Real ones have about 150.
pub(super) const VALUES: usize = 1024;
/// Bytes in one string.
pub(super) const TEXT: usize = 512;
const COLUMNS: usize = 64;

struct Cells<const N: usize, const MIN: usize>([i64; N]);

impl<'de, const N: usize, const MIN: usize> Deserialize<'de> for Cells<N, MIN> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct Row<const N: usize, const MIN: usize>;
        impl<'de, const N: usize, const MIN: usize> Visitor<'de> for Row<N, MIN> {
            type Value = Cells<N, MIN>;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                write!(f, "a row of at least {MIN} integers")
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut row = [0; N];
                for (i, cell) in row.iter_mut().enumerate() {
                    *cell = match seq.next_element()? {
                        Some(value) => value,
                        None if i >= MIN => return Ok(Cells(row)),
                        None => return Err(Error::invalid_length(i, &self)),
                    };
                }
                while seq.next_element::<IgnoredAny>()?.is_some() {}
                Ok(Cells(row))
            }
        }
        d.deserialize_seq(Row::<N, MIN>)
    }
}

/// A wide frame table, reduced to the leading columns the charts use. Columns
/// past MIN are zero in rows that end before them.
#[derive(Default)]
pub(super) struct Table<const N: usize, const MIN: usize = N>(pub Vec<[i64; N]>);

impl<'de, const N: usize, const MIN: usize> Deserialize<'de> for Table<N, MIN> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct Rows<const N: usize, const MIN: usize>;
        impl<'de, const N: usize, const MIN: usize> Visitor<'de> for Rows<N, MIN> {
            type Value = Table<N, MIN>;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                write!(f, "a table of at most {ROWS} rows")
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut rows = Vec::new();
                while let Some(Cells::<N, MIN>(row)) = seq.next_element()? {
                    if rows.len() == ROWS {
                        return Err(Error::invalid_length(ROWS + 1, &self));
                    }
                    rows.push(row);
                }
                Ok(Table(rows))
            }
        }
        d.deserialize_seq(Rows::<N, MIN>)
    }
}

/// One small JSON value. The cell holds the values still allowed.
struct Small<'a>(&'a Cell<usize>);

impl<'de> DeserializeSeed<'de> for Small<'_> {
    type Value = Value;
    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<Value, D::Error> {
        let left = self.0.get().checked_sub(1);
        self.0
            .set(left.ok_or_else(|| D::Error::custom("too many values"))?);
        d.deserialize_any(self)
    }
}

fn short<E: Error>(text: &str) -> Result<String, E> {
    if text.len() > TEXT {
        return Err(E::custom("text is too long"));
    }
    Ok(text.to_owned())
}

impl<'de> Visitor<'de> for Small<'_> {
    type Value = Value;
    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("a small JSON value")
    }
    fn visit_unit<E: Error>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }
    fn visit_bool<E: Error>(self, v: bool) -> Result<Value, E> {
        Ok(v.into())
    }
    fn visit_i64<E: Error>(self, v: i64) -> Result<Value, E> {
        Ok(v.into())
    }
    fn visit_u64<E: Error>(self, v: u64) -> Result<Value, E> {
        Ok(v.into())
    }
    fn visit_f64<E: Error>(self, v: f64) -> Result<Value, E> {
        Ok(Number::from_f64(v).map_or(Value::Null, Value::Number))
    }
    fn visit_str<E: Error>(self, v: &str) -> Result<Value, E> {
        short(v).map(Value::String)
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Value, A::Error> {
        let mut out = Vec::new();
        while let Some(value) = seq.next_element_seed(Small(self.0))? {
            out.push(value);
        }
        Ok(Value::Array(out))
    }
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Value, A::Error> {
        let mut out = Map::new();
        while let Some(Text(key)) = map.next_key()? {
            let value = map.next_value_seed(Small(self.0))?;
            if out.insert(key, value).is_some() {
                return Err(A::Error::custom("repeated field"));
            }
        }
        Ok(Value::Object(out))
    }
}

pub(super) fn section<'de, D: Deserializer<'de>>(d: D) -> Result<Value, D::Error> {
    Small(&Cell::new(VALUES)).deserialize(d)
}

pub(super) struct Text(pub String);

impl<'de> Deserialize<'de> for Text {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct Short;
        impl Visitor<'_> for Short {
            type Value = Text;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                write!(f, "text of at most {TEXT} bytes")
            }
            fn visit_str<E: Error>(self, v: &str) -> Result<Text, E> {
                short(v).map(Text)
            }
        }
        d.deserialize_str(Short)
    }
}

/// Column names of one table.
#[derive(Default)]
pub(super) struct Names(pub Vec<String>);

impl<'de> Deserialize<'de> for Names {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct List;
        impl<'de> Visitor<'de> for List {
            type Value = Names;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                write!(f, "at most {COLUMNS} column names")
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Names, A::Error> {
                let mut names = Vec::new();
                while let Some(Text(name)) = seq.next_element()? {
                    if names.len() == COLUMNS {
                        return Err(Error::invalid_length(COLUMNS + 1, &self));
                    }
                    names.push(name);
                }
                Ok(Names(names))
            }
        }
        d.deserialize_seq(List)
    }
}
