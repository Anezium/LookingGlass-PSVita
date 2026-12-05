//! Image-backed light colours sampled on the saved presentation clock.
use crate::{assets::Assets, texture};
use anyhow::Result;
use macroquad::prelude::*;

#[derive(Clone)]
pub(crate) struct Style(Vec<Vec4>);

#[derive(Clone, Copy)]
pub(crate) enum End { Wrap, Hold }
impl Style {
    pub(crate) fn load(assets: &mut Assets, name: &str) -> Result<Option<Self>> {
        // Text styles and scene-owned lights need their owning actor clock.
        if !name.ends_with(".tga") || !assets.contains(name) {
            return Ok(None);
        }
        let image = texture::decode(assets, name)?;
        Ok(Some(Self::from_image(&image)))
    }
    fn from_image(image: &texture::RgbaImage) -> Self {
        Self(
            image
                .pixels
                .chunks_exact(4)
                .take(usize::from(image.width).min(128))
                .map(|p| vec4(p[0] as f32, p[1] as f32, p[2] as f32, p[3] as f32) / 255.)
                .collect(),
        )
    }
    #[cfg(any(test, feature = "vita_renderer"))]
    pub(super) fn sample(&self, clock: f32) -> Vec3 {
        self.rgba(clock, End::Wrap).truncate()
    }
    pub(crate) fn rgba(&self, clock: f32, end: End) -> Vec4 {
        if self.0.is_empty() || !clock.is_finite() {
            return Vec4::ONE;
        }
        let time = f64::from(clock.max(0.)) * 20.;
        let len = self.0.len() as f64;
        let frame = match end {
            End::Wrap => time % len,
            End::Hold => time.min(len - 1.),
        };
        let a = frame.floor() as usize;
        // Native styles hold the final pixel for one tick before wrapping.
        self.0[a].lerp(self.0[(a + 1).min(self.0.len() - 1)], frame.fract() as f32)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn image_style_uses_first_row_rgb_twenty_hz_and_last_pixel_hold() {
        let style = Style::from_image(&texture::RgbaImage {
            width: 2,
            height: 2,
            pixels: vec![
                0, 64, 0, 255, 200, 128, 0, 0, 255, 0, 255, 255, 255, 0, 255, 255,
            ],
        });
        assert_eq!(style.sample(0.), vec3(0., 64., 0.) / 255.);
        assert!((style.sample(0.025) - vec3(100., 96., 0.) / 255.).length() < 0.00001);
        assert_eq!(style.sample(0.075), vec3(200., 128., 0.) / 255.);
        assert!((style.rgba(0.025, End::Wrap).w - 0.5).abs() < 0.00001);
        assert_eq!(style.rgba(0.5, End::Hold), vec4(200., 128., 0., 0.) / 255.);
        assert!((style.sample(0.1) - style.sample(0.)).length() < 0.00001);
        let saved = 71.125;
        assert_eq!(style.sample(saved), style.sample(saved));
        assert_eq!(style.sample(f32::NAN), Vec3::ONE);
    }
}

impl Style {
    /// Indexed text styles have lowercase samples with optional R/G/B/A
    /// selectors. Missing RGB channels are zero, missing alpha is one.
    pub(crate) fn from_indexed(text: &str) -> Option<Self> {
        fn values(bytes: &[u8]) -> Vec<f32> {
            bytes.iter().take(128).map_while(|&b| {
                b.is_ascii_lowercase().then(|| f32::from(b - b'a') / 25.)
            }).collect()
        }
        let bytes = text.as_bytes();
        let channels = [b'R', b'G', b'B', b'A'].map(|c| bytes.iter().position(|&b| b == c));
        let out: Vec<Vec4> = if channels.iter().all(Option::is_none) {
            values(bytes).into_iter().map(|gray| Vec3::splat(gray).extend(1.)).collect()
        } else {
            let rgba = channels.map(|offset| offset.map_or_else(Vec::new, |n| values(&bytes[n + 1..])));
            let frames = rgba.iter().map(Vec::len).max().unwrap_or(0);
            (0..frames).map(|i| Vec4::from_array(std::array::from_fn(|c| {
                rgba[c].get(i).or_else(|| rgba[c].last()).copied().unwrap_or(if c == 3 { 1. } else { 0. })
            }))).collect()
        };
        (!out.is_empty()).then_some(Self(out))
    }
}
