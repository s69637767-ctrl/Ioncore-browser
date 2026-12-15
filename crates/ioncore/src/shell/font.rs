//! Shell chrome font atlas parser and glyph metrics. The binary format is
//! produced by `tools/make_font_atlas.py`; metrics are in atlas pixels.

use std::{collections::HashMap, fmt, sync::Arc};

pub const MAGIC: &[u8; 4] = b"ICFA";
pub const VERSION: u32 = 1;
pub const NOMINAL_LOGICAL_PIXELS: f32 = 14.0;
const HEADER_BYTES: usize = 32;
const RECORD_BYTES: usize = 32;
const MAX_DIMENSION: u32 = 8192;
const MAX_GLYPHS: usize = 4096;

#[derive(Debug, Clone, Copy)]
pub struct Glyph {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
    pub bearing_x: i32,
    pub bearing_y: i32,
    pub advance: u32,
}

#[derive(Debug)]
pub enum FontError {
    Truncated,
    Magic,
    Version(u32),
    Bounds(&'static str),
    Length,
    Duplicate(u32),
}

impl fmt::Display for FontError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Truncated => write!(formatter, "font atlas header is truncated"),
            Self::Magic => write!(formatter, "font atlas magic mismatch"),
            Self::Version(version) => write!(formatter, "unsupported font atlas version {version}"),
            Self::Bounds(field) => write!(formatter, "font atlas {field} is out of bounds"),
            Self::Length => write!(formatter, "font atlas pixel data length mismatch"),
            Self::Duplicate(codepoint) => {
                write!(formatter, "duplicate font glyph U+{codepoint:04X}")
            }
        }
    }
}

impl std::error::Error for FontError {}

pub struct Atlas {
    pub width: u32,
    pub height: u32,
    pub scale: u32,
    pub line_height: u32,
    pub ascent: u32,
    pub alpha: Arc<Vec<u8>>,
    glyphs: HashMap<char, Glyph>,
}

impl fmt::Debug for Atlas {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Atlas")
            .field("width", &self.width)
            .field("height", &self.height)
            .field("scale", &self.scale)
            .field("line_height", &self.line_height)
            .field("ascent", &self.ascent)
            .field("glyphs", &self.glyphs.len())
            .finish()
    }
}

fn read_u32(data: &[u8], offset: usize) -> Option<u32> {
    let bytes: [u8; 4] = data.get(offset..offset + 4)?.try_into().ok()?;
    Some(u32::from_le_bytes(bytes))
}

fn read_i32(data: &[u8], offset: usize) -> Option<i32> {
    let bytes: [u8; 4] = data.get(offset..offset + 4)?.try_into().ok()?;
    Some(i32::from_le_bytes(bytes))
}

impl Atlas {
    pub fn parse(data: &[u8]) -> Result<Self, FontError> {
        if data.len() < HEADER_BYTES {
            return Err(FontError::Truncated);
        }
        if &data[..4] != MAGIC {
            return Err(FontError::Magic);
        }
        let version = read_u32(data, 4).ok_or(FontError::Truncated)?;
        if version != VERSION {
            return Err(FontError::Version(version));
        }
        let width = read_u32(data, 8).ok_or(FontError::Truncated)?;
        let height = read_u32(data, 12).ok_or(FontError::Truncated)?;
        let scale = read_u32(data, 16).ok_or(FontError::Truncated)?;
        let line_height = read_u32(data, 20).ok_or(FontError::Truncated)?;
        let ascent = read_u32(data, 24).ok_or(FontError::Truncated)?;
        let count = read_u32(data, 28).ok_or(FontError::Truncated)? as usize;
        if width == 0
            || height == 0
            || width > MAX_DIMENSION
            || height > MAX_DIMENSION
            || scale == 0
            || line_height == 0
            || ascent > line_height
        {
            return Err(FontError::Bounds("metrics"));
        }
        if count > MAX_GLYPHS {
            return Err(FontError::Bounds("glyph count"));
        }
        let records_end = count
            .checked_mul(RECORD_BYTES)
            .and_then(|size| size.checked_add(HEADER_BYTES))
            .ok_or(FontError::Bounds("glyph table"))?;
        if records_end > data.len() {
            return Err(FontError::Truncated);
        }
        let pixels = (width as usize)
            .checked_mul(height as usize)
            .ok_or(FontError::Bounds("pixels"))?;
        if records_end.checked_add(pixels) != Some(data.len()) {
            return Err(FontError::Length);
        }
        let mut glyphs = HashMap::with_capacity(count);
        for index in 0..count {
            let offset = HEADER_BYTES + index * RECORD_BYTES;
            let codepoint = read_u32(data, offset).ok_or(FontError::Truncated)?;
            let x = read_u32(data, offset + 4).ok_or(FontError::Truncated)?;
            let y = read_u32(data, offset + 8).ok_or(FontError::Truncated)?;
            let glyph_width = read_u32(data, offset + 12).ok_or(FontError::Truncated)?;
            let glyph_height = read_u32(data, offset + 16).ok_or(FontError::Truncated)?;
            let bearing_x = read_i32(data, offset + 20).ok_or(FontError::Truncated)?;
            let bearing_y = read_i32(data, offset + 24).ok_or(FontError::Truncated)?;
            let advance = read_u32(data, offset + 28).ok_or(FontError::Truncated)?;
            let ch = char::from_u32(codepoint).ok_or(FontError::Bounds("codepoint"))?;
            if glyph_width > 0 || glyph_height > 0 {
                let right = x
                    .checked_add(glyph_width)
                    .ok_or(FontError::Bounds("glyph x"))?;
                let bottom = y
                    .checked_add(glyph_height)
                    .ok_or(FontError::Bounds("glyph y"))?;
                if right > width || bottom > height {
                    return Err(FontError::Bounds("glyph rect"));
                }
            }
            if glyphs.contains_key(&ch) {
                return Err(FontError::Duplicate(codepoint));
            }
            glyphs.insert(
                ch,
                Glyph {
                    x,
                    y,
                    width: glyph_width,
                    height: glyph_height,
                    bearing_x,
                    bearing_y,
                    advance,
                },
            );
        }
        let alpha = Arc::new(data[records_end..].to_vec());
        Ok(Self {
            width,
            height,
            scale,
            line_height,
            ascent,
            alpha,
            glyphs,
        })
    }

    pub fn glyph(&self, ch: char) -> Option<Glyph> {
        self.glyphs
            .get(&ch)
            .copied()
            .or_else(|| self.glyphs.get(&'?').copied())
    }

    pub fn glyph_count(&self) -> usize {
        self.glyphs.len()
    }
}

#[cfg(feature = "cef-shell")]
pub fn bundled() -> Result<Atlas, FontError> {
    Atlas::parse(include_bytes!(concat!(env!("OUT_DIR"), "/font_atlas.bin")))
}

/// Build an in-memory atlas for layout tests that do not need real glyph
/// rasterization. Every printable ASCII character advances by 8 logical
/// pixels and has a 0x0 ink box.
#[cfg(test)]
pub fn synthetic() -> Atlas {
    let mut glyphs = HashMap::new();
    for code in 0x20u32..0x7f {
        if let Some(ch) = char::from_u32(code) {
            glyphs.insert(
                ch,
                Glyph {
                    x: 0,
                    y: 0,
                    width: 1,
                    height: 1,
                    bearing_x: 0,
                    bearing_y: 0,
                    advance: 16,
                },
            );
        }
    }
    Atlas {
        width: 1,
        height: 1,
        scale: 2,
        line_height: 36,
        ascent: 28,
        alpha: Arc::new(vec![255]),
        glyphs,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Vec<u8> {
        let mut data = Vec::new();
        data.extend_from_slice(MAGIC);
        for value in [VERSION, 2, 2, 2, 4, 3, 1] {
            data.extend_from_slice(&value.to_le_bytes());
        }
        // 'A': x=1, y=1, w=1, h=1, bearing=(0,0), advance=2
        for value in [u32::from('A'), 1, 1, 1, 1] {
            data.extend_from_slice(&value.to_le_bytes());
        }
        data.extend_from_slice(&0i32.to_le_bytes());
        data.extend_from_slice(&0i32.to_le_bytes());
        data.extend_from_slice(&2u32.to_le_bytes());
        data.extend_from_slice(&[0, 10, 20, 30]);
        data
    }

    #[test]
    fn parses_metrics_and_rejects_corruption() {
        let result = Atlas::parse(&sample());
        assert!(result.is_ok());
        let Ok(atlas) = result else {
            return;
        };
        assert_eq!((atlas.width, atlas.height, atlas.scale), (2, 2, 2));
        assert_eq!((atlas.line_height, atlas.ascent), (4, 3));
        assert_eq!(atlas.glyph_count(), 1);
        let glyph = atlas.glyph('A');
        assert!(glyph.is_some_and(|glyph| glyph.advance == 2 && glyph.width == 1));
        assert!(atlas.glyph('B').is_none());
        assert!(matches!(
            Atlas::parse(&sample()[..8]),
            Err(FontError::Truncated)
        ));
        let mut wrong_magic = sample();
        wrong_magic[0] = b'X';
        assert!(matches!(Atlas::parse(&wrong_magic), Err(FontError::Magic)));
        let mut wrong_length = sample();
        wrong_length.pop();
        assert!(matches!(
            Atlas::parse(&wrong_length),
            Err(FontError::Length)
        ));
        let mut out_of_bounds = sample();
        // Glyph record x (offset 32 + 4) exceeds atlas width 2.
        out_of_bounds[36..40].copy_from_slice(&9u32.to_le_bytes());
        assert!(matches!(
            Atlas::parse(&out_of_bounds),
            Err(FontError::Bounds("glyph rect"))
        ));
    }
}
