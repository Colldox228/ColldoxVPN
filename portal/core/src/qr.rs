//! QR codes of profile links and wg-quick configurations: PNG for the bot
//! (`sendPhoto`), SVG for the site (inline, no external resources).
//!
//! The encoded text contains private keys: it is never put into the
//! picture's title or alt text, only into the modules.

use qrcode::{Color, EcLevel, QrCode};

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum QrError {
    #[error("text is too long for a QR code")]
    TooLong,
    #[error("PNG encoding failed: {0}")]
    Png(String),
}

/// Quiet zone around the code, in modules (the standard asks for 4).
const QUIET: usize = 4;

/// Medium error correction when it fits (better scanning from screens),
/// low for very long texts.
fn encode(text: &str) -> Result<QrCode, QrError> {
    QrCode::with_error_correction_level(text.as_bytes(), EcLevel::M)
        .or_else(|_| QrCode::with_error_correction_level(text.as_bytes(), EcLevel::L))
        .map_err(|_| QrError::TooLong)
}

/// Modules (with the quiet zone) as rows of booleans, `true` = dark.
pub fn matrix(text: &str) -> Result<Vec<Vec<bool>>, QrError> {
    let code = encode(text)?;
    let w = code.width();
    let colors = code.to_colors();
    let size = w + 2 * QUIET;
    let mut rows = vec![vec![false; size]; size];
    for y in 0..w {
        for x in 0..w {
            rows[y + QUIET][x + QUIET] = colors[y * w + x] == Color::Dark;
        }
    }
    Ok(rows)
}

/// PNG (8-bit grayscale), about 1000 px wide, at least 4 px per module.
pub fn png(text: &str) -> Result<Vec<u8>, QrError> {
    let m = matrix(text)?;
    let n = m.len();
    let scale = (1000 / n).clamp(4, 16);
    let px = n * scale;
    let mut data = vec![255u8; px * px];
    for (y, row) in m.iter().enumerate() {
        for (x, &dark) in row.iter().enumerate() {
            if dark {
                for dy in 0..scale {
                    let start = (y * scale + dy) * px + x * scale;
                    data[start..start + scale].fill(0);
                }
            }
        }
    }
    let mut out = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut out, px as u32, px as u32);
        enc.set_color(png::ColorType::Grayscale);
        enc.set_depth(png::BitDepth::Eight);
        enc.set_compression(png::Compression::Fast);
        let mut w = enc
            .write_header()
            .map_err(|e| QrError::Png(e.to_string()))?;
        w.write_image_data(&data)
            .map_err(|e| QrError::Png(e.to_string()))?;
        w.finish().map_err(|e| QrError::Png(e.to_string()))?;
    }
    Ok(out)
}

/// Standalone SVG: one path, scalable, `title` for accessibility (do not
/// pass the encoded secret as the title).
pub fn svg(text: &str, title: &str) -> Result<String, QrError> {
    let m = matrix(text)?;
    let n = m.len();
    let mut d = String::new();
    for (y, row) in m.iter().enumerate() {
        let mut x = 0;
        while x < n {
            if row[x] {
                let start = x;
                while x < n && row[x] {
                    x += 1;
                }
                d.push_str(&format!("M{start} {y}h{}v1h-{}z", x - start, x - start));
            } else {
                x += 1;
            }
        }
    }
    Ok(format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 {n} {n}\" shape-rendering=\"crispEdges\" role=\"img\"><title>{}</title><rect width=\"{n}\" height=\"{n}\" fill=\"#ffffff\"/><path fill=\"#000000\" d=\"{d}\"/></svg>",
        crate::telegram::escape_html(title)
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn png_is_valid_and_matches_the_matrix() {
        let text = "nyqorix://import/eyJ2IjoxfQ";
        let bytes = png(text).unwrap();
        assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n");
        let dec = png::Decoder::new(std::io::Cursor::new(bytes));
        let mut reader = dec.read_info().unwrap();
        let mut buf = vec![0; reader.output_buffer_size().unwrap()];
        let info = reader.next_frame(&mut buf).unwrap();
        assert_eq!(info.width, info.height);
        let m = matrix(text).unwrap();
        let scale = info.width as usize / m.len();
        assert!(scale >= 4);
        // Sample the centre of every module.
        for (y, row) in m.iter().enumerate() {
            for (x, &dark) in row.iter().enumerate() {
                let px = buf[(y * scale + scale / 2) * info.width as usize + x * scale + scale / 2];
                assert_eq!(px == 0, dark, "module {x},{y}");
            }
        }
        // Quiet zone is light, finder pattern corner is dark.
        assert!(!m[0][0] && !m[3][3] && m[4][4]);
    }

    #[test]
    fn long_profile_links_fit() {
        // A realistic profile link is ~1–1.4 KB.
        let text = format!("nyqorix://import/{}", "A".repeat(1400));
        let m = matrix(&text).unwrap();
        assert!(m.len() > 60);
        assert!(png(&text).unwrap().len() > 100);
        assert_eq!(matrix(&"A".repeat(10_000)), Err(QrError::TooLong));
    }

    #[test]
    fn svg_has_no_secret_in_text() {
        let secret = "nyqorix://import/SECRETSECRET";
        let s = svg(secret, "QR-код профиля <Телефон>").unwrap();
        assert!(s.starts_with("<svg xmlns=\"http://www.w3.org/2000/svg\""));
        assert!(s.contains("<title>QR-код профиля &lt;Телефон&gt;</title>"));
        assert!(!s.contains("SECRET"));
        let n = matrix(secret).unwrap().len();
        assert!(s.contains(&format!("viewBox=\"0 0 {n} {n}\"")));
        // Every dark module is covered by exactly one run.
        let dark: usize = matrix(secret)
            .unwrap()
            .iter()
            .map(|r| r.iter().filter(|&&d| d).count())
            .sum();
        let covered: usize = s
            .split('M')
            .skip(1)
            .map(|seg| {
                let h = seg.split('h').nth(1).unwrap();
                h.split('v').next().unwrap().parse::<usize>().unwrap()
            })
            .sum();
        assert_eq!(dark, covered);
    }
}
