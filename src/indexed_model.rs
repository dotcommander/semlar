//! Closed set of vector spaces. Only these descriptors can select SQL identifiers.
use crate::{CODE_MODEL, DIM, MODEL};
use anyhow::{Result, bail};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IndexedModel {
    Base,
    Code,
}

impl IndexedModel {
    pub const ALL: [Self; 2] = [Self::Base, Self::Code];

    pub fn parse(name: &str) -> Result<Self> {
        match name {
            MODEL => Ok(Self::Base),
            CODE_MODEL => Ok(Self::Code),
            _ => bail!("unsupported search model {name:?}"),
        }
    }

    pub fn from_table(table: &str) -> Result<Self> {
        match Self::ALL.into_iter().find(|model| model.table() == table) {
            Some(model) => Ok(model),
            None => bail!("unsupported passage table {table:?}"),
        }
    }

    pub const fn name(self) -> &'static str {
        match self {
            Self::Base => MODEL,
            Self::Code => CODE_MODEL,
        }
    }

    pub const fn dimensions(self) -> usize {
        match self {
            Self::Base => DIM,
            Self::Code => 256,
        }
    }

    pub const fn table(self) -> &'static str {
        match self {
            Self::Base => "base_passages",
            Self::Code => "code_passages",
        }
    }
}
