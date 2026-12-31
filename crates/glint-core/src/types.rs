//! Shared value types for the Glint IME core.

/// Modifier bit flags used by the FFI and addon layers.
pub const MOD_SHIFT: u32 = 1 << 0;
pub const MOD_CTRL: u32 = 1 << 1;
pub const MOD_ALT: u32 = 1 << 2;
pub const MOD_SUPER: u32 = 1 << 3;

/// Input method mode managed by the core state machine.
///
/// `Protected` is represented separately as a flag; `InputClass::Protected`
/// takes precedence when classifying the current input context.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Off,
    Direct,
    Composing,
    Converting,
}

impl Mode {
    pub fn as_i32(self) -> i32 {
        match self {
            Mode::Off => 0,
            Mode::Direct => 1,
            Mode::Composing => 2,
            Mode::Converting => 3,
        }
    }
    pub fn from_i32(value: i32) -> Option<Mode> {
        match value {
            0 => Some(Mode::Off),
            1 => Some(Mode::Direct),
            2 => Some(Mode::Composing),
            3 => Some(Mode::Converting),
            _ => None,
        }
    }
}

/// Classification of the current input context, including protected input.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputClass {
    Off,
    Direct,
    Composing,
    Converting,
    Protected,
}

impl InputClass {
    pub fn as_i32(self) -> i32 {
        match self {
            InputClass::Off => 0,
            InputClass::Direct => 1,
            InputClass::Composing => 2,
            InputClass::Converting => 3,
            InputClass::Protected => 4,
        }
    }
}

/// A key event translated to a logical key by the addon/layer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum KeyInput {
    Char(char),
    Space,
    Enter,
    Escape,
    Backspace,
    Up,
    Down,
    Left,
    Right,
    Tab,
}

impl KeyInput {
    /// Parse the compact key names used by the C ABI and configuration.
    pub fn parse(name: &str) -> Option<KeyInput> {
        let trimmed = name.trim();
        let lower = trimmed.to_ascii_lowercase();
        match lower.as_str() {
            "space" => return Some(KeyInput::Space),
            "enter" | "return" => return Some(KeyInput::Enter),
            "escape" | "esc" => return Some(KeyInput::Escape),
            "backspace" | "back_space" => return Some(KeyInput::Backspace),
            "up" => return Some(KeyInput::Up),
            "down" => return Some(KeyInput::Down),
            "left" => return Some(KeyInput::Left),
            "right" => return Some(KeyInput::Right),
            "tab" => return Some(KeyInput::Tab),
            _ => {}
        }
        let mut chars = trimmed.chars();
        match (chars.next(), chars.next()) {
            (Some(c), None) => Some(KeyInput::Char(c)),
            _ => None,
        }
    }

    /// Canonical lower-case name used in config matching and diagnostics.
    pub fn canonical_name(&self) -> String {
        match self {
            KeyInput::Char(c) => c.to_string(),
            KeyInput::Space => "space".to_string(),
            KeyInput::Enter => "enter".to_string(),
            KeyInput::Escape => "escape".to_string(),
            KeyInput::Backspace => "backspace".to_string(),
            KeyInput::Up => "up".to_string(),
            KeyInput::Down => "down".to_string(),
            KeyInput::Left => "left".to_string(),
            KeyInput::Right => "right".to_string(),
            KeyInput::Tab => "tab".to_string(),
        }
    }
}

/// A single conversion candidate shown by the UI.
#[derive(Clone, Debug, PartialEq)]
pub struct Candidate {
    pub surface: String,
    pub reading: String,
    pub score: f64,
    /// Origin tag: `mitsume`, `mitsume-corrected`, `dictionary`,
    /// `typo`, `fallback-kana`, `fallback-literal`.
    pub source: String,
    pub typo_confidence: Option<f64>,
}

/// Request passed to a conversion backend.
#[derive(Clone, Debug, PartialEq)]
pub struct ConversionRequest {
    pub reading: String,
    pub raw: String,
    pub context: String,
    pub limit: usize,
    pub deadline_ms: u64,
    pub generation: u64,
}

/// Conversion failure reason.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConversionError {
    Unavailable(String),
    DeadlineExceeded,
    Failed(String),
}

impl std::fmt::Display for ConversionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ConversionError::Unavailable(msg) => write!(f, "unavailable: {msg}"),
            ConversionError::DeadlineExceeded => write!(f, "deadline exceeded"),
            ConversionError::Failed(msg) => write!(f, "failed: {msg}"),
        }
    }
}

/// Event flag bits returned by `Session::poll`.
pub const EVENT_CANDIDATES: u32 = 1;
pub const EVENT_FALLBACK: u32 = 2;
pub const EVENT_STALE_DISCARDED: u32 = 4;
pub const EVENT_COMMIT: u32 = 8;

/// Reason a result was rejected by the scheduler.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RejectReason {
    Stale,
    Expired,
    Unknown,
}
