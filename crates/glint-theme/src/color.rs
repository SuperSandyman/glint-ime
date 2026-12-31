//! Color parsing, blending and WCAG contrast helpers.

use std::fmt;

/// 8-bit RGBA color.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Color {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Default for Color {
    fn default() -> Self {
        Self::rgb(0, 0, 0)
    }
}

impl Color {
    pub const fn rgb(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b, a: 255 }
    }

    /// Parse `#RRGGBB` or `#RRGGBBAA` (leading `#` required).
    pub fn parse_hex(input: &str) -> Result<Self, ColorError> {
        let s = input.trim();
        let hex = s
            .strip_prefix('#')
            .ok_or_else(|| ColorError::new(format!("color '{input}' must start with '#'")))?;
        if hex.len() != 6 && hex.len() != 8 {
            return Err(ColorError::new(format!(
                "color '{input}' must have 6 or 8 hex digits"
            )));
        }
        if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(ColorError::new(format!(
                "color '{input}' contains non-hex characters"
            )));
        }
        let r = u8::from_str_radix(&hex[0..2], 16).unwrap();
        let g = u8::from_str_radix(&hex[2..4], 16).unwrap();
        let b = u8::from_str_radix(&hex[4..6], 16).unwrap();
        let a = if hex.len() == 8 {
            u8::from_str_radix(&hex[6..8], 16).unwrap()
        } else {
            255
        };
        Ok(Self { r, g, b, a })
    }

    /// Canonical lowercase hex (`#rrggbb`, or `#rrggbbaa` if not opaque).
    pub fn to_hex(self) -> String {
        if self.a == 255 {
            format!("#{:02x}{:02x}{:02x}", self.r, self.g, self.b)
        } else {
            format!("#{:02x}{:02x}{:02x}{:02x}", self.r, self.g, self.b, self.a)
        }
    }

    /// Classicui-safe opaque hex string.
    pub fn to_rgb_hex(self) -> String {
        format!("#{:02x}{:02x}{:02x}", self.r, self.g, self.b)
    }

    /// Alpha-composite `overlay` over `self` (used for the low-intensity glow).
    pub fn blend_over(self, overlay: Color, alpha: f32) -> Color {
        let a = alpha.clamp(0.0, 1.0) as f64;
        let blend = |base: u8, over: u8| -> u8 {
            let value = base as f64 * (1.0 - a) + over as f64 * a;
            value.round().clamp(0.0, 255.0) as u8
        };
        Color::rgb(
            blend(self.r, overlay.r),
            blend(self.g, overlay.g),
            blend(self.b, overlay.b),
        )
    }

    /// WCAG relative luminance (sRGB).
    pub fn relative_luminance(self) -> f64 {
        fn linear(channel: u8) -> f64 {
            let c = channel as f64 / 255.0;
            if c <= 0.04045 {
                c / 12.92
            } else {
                ((c + 0.055) / 1.055).powf(2.4)
            }
        }
        0.2126 * linear(self.r) + 0.7152 * linear(self.g) + 0.0722 * linear(self.b)
    }
}

impl fmt::Display for Color {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_hex())
    }
}

/// Color parse failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColorError {
    pub message: String,
}

impl ColorError {
    fn new(message: String) -> Self {
        Self { message }
    }
}

impl fmt::Display for ColorError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ColorError {}

/// WCAG contrast ratio between two opaque colors (1.0 ..= 21.0).
pub fn contrast_ratio(a: Color, b: Color) -> f64 {
    let la = a.relative_luminance();
    let lb = b.relative_luminance();
    let (hi, lo) = if la >= lb { (la, lb) } else { (lb, la) };
    (hi + 0.05) / (lo + 0.05)
}

/// Choose black or white text for readable foreground on `background`.
pub fn readable_foreground(background: Color) -> Color {
    let black = Color::rgb(0, 0, 0);
    let white = Color::rgb(255, 255, 255);
    if contrast_ratio(black, background) >= contrast_ratio(white, background) {
        black
    } else {
        white
    }
}
