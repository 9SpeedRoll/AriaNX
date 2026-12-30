//! Stream the wide frame tables out of a saved file. A table can hold
//! thousands of rows, so keep only the leading columns the charts use.
use serde::de::{Deserialize, Deserializer, IgnoredAny, SeqAccess, Visitor};
use std::fmt;

/// Well above any recording this app writes. A damaged or foreign file must
/// not exhaust memory.
const LIMIT: usize = 65_536;

struct Cells<const N: usize>([i64; N]);

impl<'de, const N: usize> Deserialize<'de> for Cells<N> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct Row<const N: usize>;
        impl<'de, const N: usize> Visitor<'de> for Row<N> {
            type Value = Cells<N>;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                write!(f, "a row of at least {N} integers")
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Cells<N>, A::Error> {
                let mut row = [0; N];
                for (i, cell) in row.iter_mut().enumerate() {
                    *cell = seq
                        .next_element()?
                        .ok_or_else(|| serde::de::Error::invalid_length(i, &self))?;
                }
                while seq.next_element::<IgnoredAny>()?.is_some() {}
                Ok(Cells(row))
            }
        }
        d.deserialize_seq(Row)
    }
}

#[derive(Default)]
pub(super) struct Table<const N: usize>(pub Vec<[i64; N]>);

impl<'de, const N: usize> Deserialize<'de> for Table<N> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct Rows<const N: usize>;
        impl<'de, const N: usize> Visitor<'de> for Rows<N> {
            type Value = Table<N>;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("a table of rows")
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Table<N>, A::Error> {
                let mut rows = Vec::new();
                while rows.len() < LIMIT {
                    let Some(Cells(row)) = seq.next_element()? else {
                        return Ok(Table(rows));
                    };
                    rows.push(row);
                }
                while seq.next_element::<IgnoredAny>()?.is_some() {}
                Ok(Table(rows))
            }
        }
        d.deserialize_seq(Rows)
    }
}
