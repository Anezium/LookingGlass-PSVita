//! The credits scroller from `ui/credits.urc`: an `AutoScroll` widget (`rect 30 95 246 280`,
//! `scrollspeed 1.2`, `forcescissor`) holding 258 `addline` rows and inline `addimage` pictures
//! (Alice, Bill and 30 `ui/bar` separators). It scrolls on its own; the EA and Rogue logo
//! buttons swap places and jump to their section (`resetscroll`, `resetscroll 161`).
//!
//! Units, assumed until a PC capture confirms them: a row is [`LINE`] canvas pixels, scroll
//! positions and `resetscroll` count rows (161 puts the Rogue header, row 169, in view),
//! `scrollspeed` is rows per second, and an `addimage` y offset counts rows from the row it
//! follows (the bars use -0.2, a nudge up under their heading).
use super::*;

/// Row pitch in canvas pixels: 14 rows fill the 280-pixel viewport.
pub(super) const LINE: f32 = 20.;
/// `resetscroll 161` on the Rogue logo.
pub(super) const ROGUE_ROW: f32 = 161.;

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Inline {
    /// Rows added before this image.
    pub(super) row: usize,
    pub(super) name: String,
    /// x in pixels from the viewport's left edge, y in rows.
    pub(super) offset: Vec2,
    pub(super) size: Vec2,
}

#[derive(Clone, Debug, Default)]
pub(super) struct Credits {
    pub(super) lines: Vec<String>,
    pub(super) images: Vec<Inline>,
    pub(super) rect: Rect,
    /// Rows per second.
    pub(super) speed: f32,
    /// The row at the top of the viewport; negative while the text enters from below.
    pub(super) position: f32,
    /// Rogue_Glow is shown and EA_Glow hidden (the page's `showcommand` state).
    pub(super) rogue: bool,
    clock: Option<f64>,
}

impl Credits {
    /// Reads the `addline` and `addimage` rows of `credits.urc` in file order.
    pub(super) fn parse(source: &str, rect: Rect, speed: f32) -> Result<Self> {
        let mut out = Self { rect, speed, rogue: true, ..Self::default() };
        for line in source.lines() {
            let t = bsp::tokens(line)?;
            match t.first().map(String::as_str) {
                Some("addline") => out.lines.push(t.get(1).cloned().unwrap_or_default()),
                Some("addimage") if t.len() == 6 => {
                    let n = t[2..6]
                        .iter()
                        .map(|s| s.parse::<f32>())
                        .collect::<std::result::Result<Vec<_>, _>>()?;
                    ensure!(
                        n.iter().all(|v| v.is_finite() && v.abs() <= 4096.) && n[2] >= 0. && n[3] >= 0.,
                        "Invalid credits image"
                    );
                    out.images.push(Inline {
                        row: out.lines.len(),
                        name: t[1].to_ascii_lowercase(),
                        offset: vec2(n[0], n[1]),
                        size: vec2(n[2], n[3]),
                    });
                }
                _ => (),
            }
        }
        ensure!(!out.lines.is_empty() && out.lines.len() < 4096, "Invalid credits text");
        ensure!(rect.w > 0. && rect.h >= LINE, "Invalid credits viewport");
        Ok(out)
    }
    /// Rows the viewport shows.
    pub(super) fn visible(&self) -> f32 {
        self.rect.h / LINE
    }
    /// The row past the last text or picture.
    pub(super) fn end(&self) -> f32 {
        self.images
            .iter()
            .map(|i| i.row as f32 + i.offset.y + i.size.y / LINE)
            .fold(self.lines.len() as f32, f32::max)
    }
    pub(super) fn open(&mut self) {
        self.position = 0.;
        self.rogue = true;
        self.clock = None;
    }
    /// Advances the scroll to `now` (seconds). A stall longer than 0.1 s counts as 0.1 s.
    pub(super) fn tick(&mut self, now: f64) {
        let dt = self.clock.map_or(0., |last| (now - last).clamp(0., 0.1)) as f32;
        self.clock = Some(now);
        self.step(dt);
    }
    pub(super) fn step(&mut self, dt: f32) {
        self.position += self.speed * dt;
        if self.position > self.end() {
            // Round again, entering from below.
            self.position = -self.visible();
        }
    }
    /// Previous/Next: a page of rows; the scroll keeps running from there.
    pub(super) fn page(&mut self, delta: i32) {
        let page = (self.visible() - 1.).max(1.);
        self.position = (self.position + delta as f32 * page).clamp(-self.visible(), self.end());
    }
    /// The shown logo: hide it, show the other, and jump to its section.
    pub(super) fn logo(&mut self) {
        self.position = if self.rogue { ROGUE_ROW } else { 0. };
        self.rogue = !self.rogue;
    }
    /// Rows inside the viewport: index, row rectangle and opacity. A row cut by the viewport
    /// edge fades by the part still inside, so text never draws outside the scissor.
    pub(super) fn rows(&self) -> impl Iterator<Item = (usize, Rect, f32)> + '_ {
        let first = self.position.floor().max(0.) as usize;
        let last = ((self.position + self.visible()).ceil().max(0.) as usize + 1).min(self.lines.len());
        (first..last).filter_map(move |i| {
            let y = self.rect.y + (i as f32 - self.position) * LINE;
            let inside = (y + LINE).min(self.rect.bottom()) - y.max(self.rect.y);
            (inside > 0.).then(|| (i, Rect::new(self.rect.x, y, self.rect.w, LINE), (inside / LINE).min(1.)))
        })
    }
    /// Pictures inside the viewport: name, clipped destination, and the drawn part of the
    /// picture as fractions of its size.
    pub(super) fn pictures(&self) -> impl Iterator<Item = (&str, Rect, Rect)> + '_ {
        self.images.iter().filter_map(move |image| {
            let at = vec2(
                self.rect.x + image.offset.x,
                self.rect.y + (image.row as f32 + image.offset.y - self.position) * LINE,
            );
            let full = Rect::new(at.x, at.y, image.size.x, image.size.y);
            let clip = clip(full, self.rect)?;
            let part = Rect::new(
                (clip.x - full.x) / full.w,
                (clip.y - full.y) / full.h,
                clip.w / full.w,
                clip.h / full.h,
            );
            Some((image.name.as_str(), clip, part))
        })
    }
}

/// `r` cut to `viewport`, or `None` when nothing is left.
pub(super) fn clip(r: Rect, viewport: Rect) -> Option<Rect> {
    let x = r.x.max(viewport.x);
    let y = r.y.max(viewport.y);
    let w = r.right().min(viewport.right()) - x;
    let h = r.bottom().min(viewport.bottom()) - y;
    (w > 0. && h > 0. && r.w > 0. && r.h > 0.).then(|| Rect::new(x, y, w, h))
}

impl Menu {
    /// The `AutoScroll` widget: text rows, then the inline pictures over them.
    pub(super) fn draw_credits(&self, canvas: Canvas) {
        for (i, r, alpha) in self.credits.rows() {
            self.ui.font.draw(canvas, &self.credits.lines[i], r, 18., Color::new(0., 0., 0., alpha));
        }
        for (name, dest, part) in self.credits.pictures() {
            let Some(stages) = self.arts.get(name) else { continue };
            let time = get_time() as f32;
            let d = canvas.rect(dest);
            for stage in stages {
                let frame = stage.frame(time);
                let Some(texture) = self.textures.get(&stage.images[frame.image]) else { continue };
                let size = vec2(texture.width(), texture.height());
                let bound = self.blends.bind(stage.blend);
                draw_texture_ex(
                    texture,
                    d.x,
                    d.y,
                    stage.color(frame, 1.),
                    DrawTextureParams {
                        dest_size: Some(d.size()),
                        source: Some(Rect::new(part.x * size.x, part.y * size.y, part.w * size.x, part.h * size.y)),
                        ..Default::default()
                    },
                );
                if bound {
                    gl_use_default_material();
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const VIEW: Rect = Rect { x: 30., y: 95., w: 246., h: 280. };

    fn sample() -> Credits {
        let mut source = String::from("addimage \"ui/credits/alice\" 96 5 64 128\n");
        for i in 0..40 {
            source.push_str(&format!("addline \"Row {i}\"\n"));
            if i % 10 == 3 {
                source.push_str("addimage \"ui/bar\" 47 -0.2 150 4\n");
            }
        }
        source.push_str("// addimage \"ui/credits/rabbit\" 60 0 128 128\n");
        Credits::parse(&source, VIEW, 1.2).unwrap()
    }

    fn assert_inside(r: Rect) {
        assert!(r.x >= VIEW.x - 1e-3 && r.y >= VIEW.y - 1e-3, "{r:?}");
        assert!(r.right() <= VIEW.right() + 1e-3 && r.bottom() <= VIEW.bottom() + 1e-3, "{r:?}");
    }

    #[test]
    fn parse_keeps_file_order_and_skips_commented_images() {
        let c = sample();
        assert_eq!(c.lines.len(), 40);
        assert_eq!(c.images.len(), 5);
        assert_eq!(c.images[0], Inline { row: 0, name: "ui/credits/alice".into(), offset: vec2(96., 5.), size: vec2(64., 128.) });
        assert_eq!(c.images[1].row, 4, "the bar follows Row 3");
        assert!(c.rogue);
        assert!(Credits::parse("addimage \"x\" 1 2 -3 4\naddline \"a\"", VIEW, 1.).is_err());
        assert!(Credits::parse("", VIEW, 1.).is_err());
    }

    #[test]
    fn scrolls_on_its_own_and_wraps_from_below() {
        let mut c = sample();
        c.open();
        c.tick(10.);
        assert_eq!(c.position, 0., "the first tick only starts the clock");
        for i in 1..=30 {
            c.tick(10. + i as f64 / 30.);
        }
        assert!((c.position - 1.2).abs() < 1e-3, "1.2 rows in one second: {}", c.position);
        c.tick(100.);
        assert!((c.position - 1.32).abs() < 1e-3, "a long stall counts as 0.1 s: {}", c.position);
        c.position = c.end() - 0.01;
        c.step(0.1);
        assert_eq!(c.position, -c.visible());
        assert!(c.rows().next().is_none() && c.pictures().next().is_none(), "empty viewport while entering");
        c.step(0.75);
        assert_eq!(c.rows().map(|r| r.0).collect::<Vec<_>>(), vec![0]);
    }

    #[test]
    fn rows_and_pictures_stay_inside_the_viewport() {
        let mut c = sample();
        c.open();
        for step in 0..600 {
            c.position = -c.visible() + step as f32 * 0.137;
            for (i, r, alpha) in c.rows() {
                assert!(i < c.lines.len());
                assert!((0. ..=1.).contains(&alpha) && alpha > 0.);
                // Only the part inside shows: a row clipped by the edge fades by that much.
                let inside = clip(r, VIEW).unwrap();
                assert!((inside.h / LINE - alpha).abs() < 1e-3);
            }
            for (_, dest, part) in c.pictures() {
                assert_inside(dest);
                assert!(part.x >= 0. && part.y >= 0. && part.right() <= 1. + 1e-4 && part.bottom() <= 1. + 1e-4);
                assert!(part.w > 0. && part.h > 0.);
            }
        }
        // At the top: Alice is whole, five rows down, centred by her x offset.
        c.position = 0.;
        let (name, dest, part) = c.pictures().next().unwrap();
        assert_eq!(name, "ui/credits/alice");
        assert_eq!(dest, Rect::new(126., 195., 64., 128.));
        assert_eq!(part, Rect::new(0., 0., 1., 1.));
        assert_eq!(c.rows().count(), 14);
        // Half a row scrolled: the top row is half inside and half transparent.
        c.position = 0.5;
        let (i, _, alpha) = c.rows().next().unwrap();
        assert_eq!((i, alpha), (0, 0.5));
    }

    #[test]
    fn logos_swap_and_jump_and_paging_stays_in_range() {
        let mut c = sample();
        c.open();
        c.position = 7.;
        c.logo();
        assert_eq!((c.position, c.rogue), (ROGUE_ROW, false), "Rogue jumps to its section, EA shows");
        c.logo();
        assert_eq!((c.position, c.rogue), (0., true), "EA resets to the top");
        c.page(-1);
        assert_eq!(c.position, 1. - c.visible(), "a page is one row less than the viewport");
        c.page(-1);
        assert_eq!(c.position, -c.visible());
        for _ in 0..20 {
            c.page(1);
        }
        assert_eq!(c.position, c.end());
    }

    #[test]
    fn stock_credits_match_the_retail_widget() -> Result<()> {
        let Some(base) = std::env::var_os("ALICE_BASE_DIR") else { return Ok(()) };
        let mut assets = crate::assets::Assets::open(std::path::Path::new(&base))?;
        let source = String::from_utf8_lossy(&assets.read("ui/credits.urc")?).into_owned();
        let widgets = layout(&source)?;
        let scroll = widgets.iter().find(|w| w.kind == "AutoScroll").unwrap();
        assert_eq!(scroll.rect, VIEW);
        assert_eq!(scroll.value("scrollspeed"), "1.2");
        let c = Credits::parse(&source, scroll.rect, 1.2)?;
        assert_eq!(c.lines.len(), 258);
        assert_eq!(c.lines[169], "=== For Rogue Entertainment ===");
        let count = |n: &str| c.images.iter().filter(|i| i.name == n).count();
        assert_eq!((count("ui/credits/alice"), count("ui/credits/bill"), count("ui/bar")), (1, 1, 30));
        for image in &c.images {
            assert!(assets.contains(&format!("{}.tga", image.name)), "{}", image.name);
        }
        // resetscroll 161 shows the Rogue header in the viewport.
        let mut c = c;
        c.open();
        c.logo();
        assert!(c.rows().any(|(i, _, a)| i == 169 && a == 1.));
        Ok(())
    }
}
