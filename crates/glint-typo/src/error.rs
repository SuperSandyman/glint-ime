use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TypoError {
    Io(String),
    Parse(String),
    Model(String),
    Config(String),
    Feature(String),
}

impl fmt::Display for TypoError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TypoError::Io(m) => write!(f, "io error: {m}"),
            TypoError::Parse(m) => write!(f, "parse error: {m}"),
            TypoError::Model(m) => write!(f, "model error: {m}"),
            TypoError::Config(m) => write!(f, "config error: {m}"),
            TypoError::Feature(m) => write!(f, "feature error: {m}"),
        }
    }
}

impl std::error::Error for TypoError {}

impl From<std::io::Error> for TypoError {
    fn from(e: std::io::Error) -> Self {
        TypoError::Io(e.to_string())
    }
}
