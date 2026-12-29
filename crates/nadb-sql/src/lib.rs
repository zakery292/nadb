//! nadb-sql: reads the MySQL dialect (dumps first, queries next), keeps
//! tables as rows and indexes on the storage engine — doc 08.

pub mod adjust;
pub mod aes;
pub mod access;
pub mod acl;
mod autoinc;
mod exprtext;
pub mod ast;
pub mod big;
pub mod binfn;
pub mod bycopy;
pub mod canon;
pub mod catalog;
pub mod checks;
pub mod collate;
pub mod eval;
pub mod exec;
pub mod fk;
pub mod alter;
pub mod dates;
pub mod commontype;
pub mod deprecated;
pub mod describe;
pub mod ddl;
pub mod fsum;
pub mod fullname;
pub mod funcs;
pub mod hashfn;
mod inflate;
pub mod infoschema;
pub mod json;
pub mod jsonfn;
pub mod lexer;
pub mod load;
pub mod parser;
pub mod placed;
mod names;
pub use query::policy;
pub mod query;
pub mod rare;
pub mod rules;
mod refnames;
pub mod regexpfn;
pub mod showstatus;
pub mod session;
pub mod split;
pub mod temporary;
pub mod tz;
#[cfg(test)]
mod testkit;
pub mod upkeep;
pub mod value;
pub mod views;
pub mod warn;
mod zone;

pub use parser::{parse_in, parse_script, ParseError, Parsed, Parser};
