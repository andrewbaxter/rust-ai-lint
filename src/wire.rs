use serde::{
    Deserialize,
    Serialize,
};

pub const BINARY_PACKAGES_ENV: &str = "RUST_AI_LINT_BINARY_PACKAGES";
pub const TESTED_TARGETS_ENV: &str = "RUST_AI_LINT_TESTED_TARGETS";
pub const WRAP_ENV: &str = "RUST_AI_LINT_WRAP";

#[derive(Serialize, Deserialize)]
pub struct Def {
    pub exempt: bool,
    pub inlinable: bool,
    pub key: String,
    pub kind: String,
    pub line: usize,
    pub lines: usize,
    pub movable: bool,
    pub name: String,
    pub path: String,
    pub scopes: Vec<Scope>,
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Problem {
    pub check: String,
    pub line: usize,
    pub message: String,
    pub path: String,
}

#[derive(Serialize, Deserialize, Default)]
pub struct Report {
    pub defs: Vec<Def>,
    pub problems: Vec<Problem>,
    pub uses: Vec<Use>,
}

pub fn report_name(extra_filename: &str) -> String {
    return format!("rust-ai-lint{}.json", extra_filename);
}

#[derive(Serialize, Deserialize, Clone)]
pub struct Scope {
    pub key: String,
    pub label: String,
}

#[derive(Serialize, Deserialize)]
pub struct Use {
    pub generated: bool,
    pub key: String,
    pub scopes: Vec<Scope>,
    pub site: String,
    pub test: bool,
}
