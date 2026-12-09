//! A clean game frame stays on the GPU until a save needs a small JPEG preview.
use anyhow::{ensure, Context, Result};
use macroquad::prelude::*;
use serde::{Deserialize, Serialize};

const MAX_BYTES: usize = 128 * 1024;
#[derive(Clone, Serialize, Deserialize)]
pub struct Preview {
    jpeg: Vec<u8>,
}
/// The preview's bounding box. Stock frames are resized into it; a GPU thumbnail is drawn at it.
const PREVIEW_MAX: (u32, u32) = (320, 240);

/// The size `resize(320, 240)` gives a `width` x `height` frame: the largest aspect-preserving
/// fit, rounded as the image crate rounds. 960x544 gives 320x181; exact 16:9 gives 320x180.
#[cfg(any(feature = "vita_renderer", test))]
pub(crate) fn thumbnail_size(width: u32, height: u32) -> (u32, u32) {
    let (w, h) = (f64::from(width.max(1)), f64::from(height.max(1)));
    let ratio = (f64::from(PREVIEW_MAX.0) / w).min(f64::from(PREVIEW_MAX.1) / h);
    (((w * ratio).round() as u32).max(1), ((h * ratio).round() as u32).max(1))
}

impl Preview {
    #[cfg(test)]
    fn encode_oriented(frame: Image, flip: bool) -> Result<Self> {
        Self::encode_with(frame, flip, false)
    }
    /// `presized`: the frame is a GPU thumbnail already inside the preview box, so it is encoded
    /// as is. Stock frames (`presized` false) always go through the resize, small ones included.
    fn encode_with(frame: Image, flip: bool, presized: bool) -> Result<Self> {
        let mut pixels =
            image::RgbaImage::from_raw(frame.width.into(), frame.height.into(), frame.bytes)
                .context("Invalid preview frame")?;
        if flip { image::imageops::flip_vertical_in_place(&mut pixels); }
        let fits = pixels.width() <= PREVIEW_MAX.0 && pixels.height() <= PREVIEW_MAX.1;
        let small = if presized && fits {
            image::DynamicImage::ImageRgba8(pixels).to_rgb8()
        } else {
            image::DynamicImage::ImageRgba8(pixels)
                .resize(PREVIEW_MAX.0, PREVIEW_MAX.1, image::imageops::FilterType::Triangle)
                .to_rgb8()
        };
        let mut jpeg = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 85).encode(
            &small,
            small.width(),
            small.height(),
            image::ColorType::Rgb8,
        )?;
        ensure!(jpeg.len() <= MAX_BYTES, "Preview is too large");
        Ok(Self { jpeg })
    }
    #[cfg(test)]
    pub(crate) fn fixture(color: Color) -> Self {
        Readback::fixture(color).encode().unwrap()
    }
    pub fn from_value(value: serde_json::Value) -> Option<Self> {
        serde_json::from_value::<Self>(value)
            .ok()
            .filter(|p| p.jpeg.len() <= MAX_BYTES)
    }
    pub fn image(&self) -> Result<image::RgbaImage> {
        ensure!(self.jpeg.len() <= MAX_BYTES, "Preview is too large");
        let mut reader = image::io::Reader::with_format(
            std::io::Cursor::new(&self.jpeg),
            image::ImageFormat::Jpeg,
        );
        let mut limits = image::io::Limits::default();
        limits.max_image_width = Some(320);
        limits.max_image_height = Some(240);
        limits.max_alloc = Some(4 * 1024 * 1024);
        reader.limits(limits);
        Ok(reader.decode()?.to_rgba8())
    }
    pub fn texture(&self) -> Option<Texture2D> {
        let image = self.image().ok()?;
        let texture =
            crate::texture::upload_rgba8(image.width() as u16, image.height() as u16, &image);
        texture.set_filter(FilterMode::Linear);
        Some(texture)
    }
}

// grab_screen copies the DEFAULT framebuffer with glCopyTexImage2D (VitaGL
// glReadPixels + glTexImage2D). get_texture_data reads that copy through an FBO.
// With the pinned HAVE_UNFLIPPED_FBOS driver these two bottom-up readbacks
// cancel: the resulting bytes are already top-down. Capture is AFTER present_3d,
// so the scaled target's shader V correction has already happened. Scale does
// not enter this decision. Desktop's ordinary GL copy/read convention is kept.
#[cfg(any(test, all(target_os = "vita", feature = "vita_renderer")))]
fn flip_readback(vita: bool, setting: &str) -> bool {
    !vita || setting == "off"
}

/// A GPU thumbnail is read from a framebuffer object it was drawn into with the panel's quad, so
/// its rows come bottom-up on every platform (see `scale::draw_thumbnail`). Unlike the stock
/// copy, no second readback cancels that, and `preview_flip` does not apply.
const THUMBNAIL_FLIP: bool = true;

/// Owned CPU pixels and their orientation. The GL texture stays with the frame.
pub(crate) struct Readback {
    frame: Image,
    flip: bool,
    /// A GPU thumbnail already inside the preview box: encoded without a resize.
    presized: bool,
}

impl Readback {
    fn new(frame: Image) -> Self {
        #[cfg(all(target_os = "vita", feature = "vita_renderer"))]
        let flip = flip_readback(true, &crate::render::vita_renderer::config().preview_flip);
        #[cfg(not(all(target_os = "vita", feature = "vita_renderer")))]
        let flip = true;
        Self { frame, flip, presized: false }
    }

    fn thumbnail(frame: Image) -> Self {
        Self { frame, flip: THUMBNAIL_FLIP, presized: true }
    }

    pub(crate) fn encode(self) -> Option<Preview> {
        Preview::encode_with(self.frame, self.flip, self.presized)
            .map_err(|error| eprintln!("Save preview unavailable: {error:#}"))
            .ok()
    }

    #[cfg(test)]
    pub(crate) fn fixture(color: Color) -> Self {
        Self::new(Image::gen_image_color(32, 24, color))
    }

    #[cfg(test)]
    pub(crate) fn from_parts(frame: Image, flip: bool) -> Self {
        Self { frame, flip, presized: false }
    }

    #[cfg(test)]
    pub(crate) fn thumbnail_from_parts(frame: Image) -> Self {
        Self::thumbnail(frame)
    }
}

/// Which capture `preview` and `readback` read.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Source {
    #[default]
    None,
    /// The stock full-frame copy in `texture`.
    Full,
    /// The GPU thumbnail in `thumbs[index]`.
    #[cfg_attr(not(any(feature = "vita_renderer", test)), allow(dead_code))]
    Thumb(usize),
}

/// Ping-pong thumbnail slots: a capture never draws into the slot a deferred checkpoint
/// still has to read, so that slot's pixels stay exactly the checkpoint's frame.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ThumbSlots {
    #[cfg(any(feature = "vita_renderer", test))]
    current: Option<usize>,
    pinned: Option<usize>,
}
#[cfg(any(feature = "vita_renderer", test))]
impl ThumbSlots {
    /// The slot the next capture draws into.
    pub(crate) fn next(&self) -> usize {
        match (self.current, self.pinned) {
            (Some(current), Some(pinned)) if current == pinned => 1 - current,
            (Some(current), _) => current,
            (None, Some(pinned)) => 1 - pinned,
            (None, None) => 0,
        }
    }
}

#[derive(Default)]
pub struct Frame {
    texture: Option<Texture2D>,
    /// `save_preview_gpu_thumb`: persistent thumbnail targets, allocated on first use.
    thumbs: [Option<RenderTarget>; 2],
    slots: ThumbSlots,
    source: Source,
    /// The last thumbnail may still be in flight on the GPU: an immediate read waits first.
    thumb_unsynced: std::cell::Cell<bool>,
}

/// A pinned thumbnail whose pixels go to the background checkpoint writer later. Dropping it
/// without `Frame::send_deferred` closes the channel and the checkpoint is written without a
/// preview, so a writer never waits for pixels nobody will send.
pub(crate) struct DeferredThumb {
    pixels: std::sync::mpsc::SyncSender<Option<Readback>>,
    slot: usize,
    /// Viewer loop tops still to pass before the read.
    frames_left: u8,
    #[cfg(target_os = "vita")]
    enqueues_at_capture: DisplayEnqueues,
}

/// The viewer reads at the third loop top after the capture (after up to three enqueues).
pub(crate) const THUMB_DEFER_FRAMES: u8 = 2;

#[cfg(any(target_os = "vita", test))]
#[derive(Clone, Copy, Default)]
struct DisplayEnqueues {
    accepted: u32,
    rejected: u32,
}

#[cfg(any(target_os = "vita", test))]
impl DisplayEnqueues {
    fn record(&mut self, rc: i32) {
        if rc < 0 { self.rejected = self.rejected.wrapping_add(1); }
        else { self.accepted = self.accepted.wrapping_add(1); }
    }

    fn retired_since(self, capture: Self) -> bool {
        // With two pending slots, the third *successful* enqueue proves the capture's
        // frame retired, provided its own enqueue wasn't among the failures.
        self.rejected == capture.rejected && self.accepted.wrapping_sub(capture.accepted) >= 3
    }
}

#[cfg(all(target_os = "vita", feature = "vita_renderer"))]
static TRACK_ENQUEUES: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
#[cfg(target_os = "vita")]
thread_local! {
    // Same thread as the capture; splash/other threads cannot contribute to its proof.
    static ENQUEUES: std::cell::Cell<DisplayEnqueues> = const {
        std::cell::Cell::new(DisplayEnqueues { accepted: 0, rejected: 0 })
    };
}

#[cfg(all(target_os = "vita", feature = "vita_renderer"))]
pub(crate) fn enable_display_retirement() {
    TRACK_ENQUEUES.store(true, std::sync::atomic::Ordering::Relaxed);
}

#[cfg(all(target_os = "vita", feature = "vita_renderer"))]
#[inline]
pub(crate) fn record_display_enqueue(rc: i32) {
    if TRACK_ENQUEUES.load(std::sync::atomic::Ordering::Relaxed) {
        ENQUEUES.with(|tracker| {
            let mut enqueues = tracker.get();
            enqueues.record(rc);
            tracker.set(enqueues);
        });
    }
}

/// Wait for the GPU so that a thumbnail drawn this frame can be read now.
fn wait_for_thumbnail() {
    // Desktop glReadPixels synchronises itself. vitaGL's FBO read may not wait at all.
    #[cfg(all(target_os = "vita", feature = "vita_renderer"))]
    crate::render::vita_renderer::gxm::vita::wait_for_gpu();
}

impl DeferredThumb {
    /// A normal read is scheduled on the third viewer loop top after the capture.
    pub(crate) fn tick(&mut self) -> bool {
        if self.frames_left == 0 { return true; }
        self.frames_left -= 1;
        false
    }

    /// If there isn't positive proof of retirement, the read must synchronise the GPU.
    pub(crate) fn retired(&self) -> bool {
        #[cfg(target_os = "vita")]
        { ENQUEUES.with(|tracker| tracker.get().retired_since(self.enqueues_at_capture)) }
        #[cfg(not(target_os = "vita"))]
        { true }
    }
}

/// Isolated native persistence/menu regression; never opens player save slots.
pub async fn check(assets: &mut crate::assets::Assets) -> Result<()> {
    use crate::{
        movement::Player,
        save::{Campaign, Game, Level, Slot, Store, View},
    };
    use std::{collections::BTreeMap, fs, path::Path};
    let crate::render::Loaded { mut scene, mut world } = crate::render::Scene::load(assets, "skool1")?;
    let mut interactions = crate::interaction::Interactions::load(&scene.map)?;
    interactions.set_entry(assets, &scene.map, "skool1", None)?;
    interactions.sync(&mut world);
    let (spawn, yaw) = crate::interaction::spawn(&scene.map, None);
    let player = Player::spawn(&world, spawn).context("Preview fixture spawn obstructed")?;
    let mut alice = crate::character::Character::load(assets)?;
    alice.reset(&player, yaw);
    let npcs = crate::npc::Npcs::load(assets, &scene.map, "skool1", None, false, false)?;
    let story = crate::story::Story::load(assets, "skool1");
    let hints = crate::cheshire::Hints::load(assets, &scene.map, "skool1")?;
    let level = Level {
        map: "skool1".into(),
        entry: None,
        interactions: interactions.snapshot(),
        npcs: npcs.snapshot(),
        story: story.snapshot(),
        hints: hints.snapshot(),
        environment_clock: 0.,
        pickup_clock: 0.,
    };
    let game = Game {
        current: level.key(),
        campaign: Campaign {
            levels: BTreeMap::from([(level.key(), level)]),
            ..Default::default()
        },
        stats: crate::inventory::Stats::for_level("skool1", None),
        view: View {
            position: player.eye(),
            yaw,
            pitch: 0.,
            third_person: false,
            flying: false,
            fullbright: false,
            spawn_landing: true,
        },
        player: player.clone(),
        recovery: Default::default(),
        character: alice.snapshot(),
    };
    let root = Path::new("private/save-preview-check");
    let fingerprint = assets.fingerprint()?;
    let store = Store::new(root.into(), fingerprint.clone());
    let mut frame = Frame::default();
    let mut throttle = crate::frame_profile::PreviewThrottle::default();
    let mut previews = Vec::new();
    for (index, turn) in [0_f32, 1.2].into_iter().enumerate() {
        clear_background(BLACK);
        let direction = vec3((yaw + turn).cos(), (yaw + turn).sin(), 0.);
        let camera = Camera3D {
            position: player.eye(),
            target: player.eye() + direction,
            up: Vec3::Z,
            fovy: 75_f32.to_radians(),
            z_near: 2.,
            z_far: 30000.,
            ..Default::default()
        };
        set_camera(&camera);
        // Non-village maps now use retained draws too; initialize the same view
        // and alpha scheduler as gameplay before capturing the clean frame.
        scene.begin_fx_view(&camera, 0., false, true);
        let transforms = interactions.transforms();
        scene.draw(player.eye(), 0., false, false, &transforms);
        if scene.retained_active() {
            scene.draw(player.eye(), 0., false, true, &transforms);
        } else {
            crate::render::depth_read_only(|| scene.draw(player.eye(), 0., false, true, &transforms));
        }
        scene.finish_fx(true);
        throttle.advance_frame();
        ensure!(throttle.capture_requested(crate::frame_profile::Mode::Full, true, true), "Save/menu request did not force a preview");
        frame.update();
        let preview = frame.preview().context("No clean frame captured")?;
        set_default_camera();
        draw_rectangle(0., 0., screen_width(), screen_height(), GREEN);
        // A menu drawn after capture must never become the stored screenshot.
        ensure!(
            frame.preview().unwrap().jpeg == preview.jpeg,
            "Menu contaminated game preview"
        );
        preview
            .image()?
            .save(format!("private/save-preview-view-{index}.png"))?;
        previews.push(preview);
        next_frame().await;
        throttle.advance_frame();
        ensure!(!throttle.capture_requested(crate::frame_profile::Mode::Full, true, false), "Normal play captured again too soon");
    }
    ensure!(
        previews[0].jpeg != previews[1].jpeg,
        "Different views produced identical previews"
    );
    store.write_with_preview(Slot::One, &game, Some(&previews[0]))?;
    let mut newer = game.clone();
    newer.stats.damage(5.);
    store.write_with_preview(Slot::One, &newer, Some(&previews[1]))?;
    let reopen = Store::new(root.into(), fingerprint);
    let loaded = reopen.read(Slot::One)?;
    ensure!(
        loaded.preview.unwrap().jpeg == previews[1].jpeg && loaded.game.stats.sanity() == 95.,
        "Overwrite mismatched state and preview"
    );
    let committed = fs::read(root.join("slot1.json"))?;
    let mut bad = newer.clone();
    bad.view.pitch = 99.;
    ensure!(
        reopen
            .write_with_preview(Slot::One, &bad, Some(&previews[0]))
            .is_err(),
        "Invalid save accepted"
    );
    ensure!(
        fs::read(root.join("slot1.json"))? == committed,
        "Failed write damaged save/preview"
    );
    fs::write(root.join("slot1.json"), b"{interrupted")?;
    let recovered = reopen.read(Slot::One)?;
    ensure!(
        recovered.backup
            && recovered.game.stats.sanity() == 100.
            && recovered.preview.unwrap().jpeg == previews[0].jpeg,
        "Backup image mismatched restored game"
    );
    reopen.write_with_preview(Slot::One, &game, Some(&previews[0]))?;
    reopen.write_with_preview(Slot::Two, &newer, Some(&previews[1]))?;
    reopen.write_with_preview(Slot::Quick, &game, Some(&previews[0]))?;
    reopen.write_with_preview(Slot::Auto, &newer, Some(&previews[1]))?;
    reopen.write_with_preview(Slot::Three, &game, Some(&previews[0]))?;
    reopen.write(Slot::Three, &game)?;
    ensure!(
        reopen.read(Slot::Three)?.preview.is_none(),
        "Legacy save retained unrelated old preview"
    );
    reopen.write(Slot::Four, &game)?;
    let mut malformed: serde_json::Value =
        serde_json::from_slice(&fs::read(root.join("slot4.json"))?)?;
    malformed["preview"] = serde_json::json!({ "jpeg": [1, 2, 3] });
    fs::write(root.join("slot4.json"), serde_json::to_vec(&malformed)?)?;
    let loaded = reopen.read(Slot::Four)?;
    ensure!(
        !loaded.backup && loaded.preview.unwrap().texture().is_none(),
        "Invalid preview prevented loading valid game"
    );
    crate::menu::Menu::load(assets)?
        .check_save_previews(&reopen)
        .await?;
    println!("PASS clean game capture, overwrite, disk reopen, failed save, matching backup, legacy/damaged image fallback and menu previews");
    Ok(())
}
impl Frame {
    pub fn has_frame(&self) -> bool { self.source != Source::None }
    pub fn clear(&mut self) {
        self.texture = None;
        // The thumbnail targets are persistent; only what `preview` reads is forgotten.
        self.source = Source::None;
    }
    /// `save_preview_gpu_thumb`: draw the scaled 3D scene into a persistent thumbnail target.
    /// Call only with the key enabled, after every 3D packet and before `present_3d`.
    /// False when no scaled target exists; the caller then takes the stock `update`.
    #[cfg(feature = "vita_renderer")]
    pub fn capture_thumbnail(&mut self, gamma: f32) -> bool {
        let (w, h) = macroquad::miniquad::window::screen_size();
        if w < 1. || h < 1. {
            return false;
        }
        let (tw, th) = thumbnail_size(w as u32, h as u32);
        let slot = self.slots.next();
        let target = &mut self.thumbs[slot];
        let drawn = crate::render::vita_renderer::draw_save_thumbnail(gamma, move || {
            if target.as_ref().is_none_or(|t| t.texture.width() as u32 != tw || t.texture.height() as u32 != th) {
                // Sample count 0: the pass owns its colour texture, with no resolve copy.
                let thumb = render_target_ex(tw, th, RenderTargetParams { sample_count: 0, depth: false });
                thumb.texture.set_filter(FilterMode::Linear);
                *target = Some(thumb);
            }
            target.as_ref().unwrap()
        });
        if drawn {
            self.slots.current = Some(slot);
            self.source = Source::Thumb(slot);
            self.thumb_unsynced.set(true);
        }
        drawn
    }
    /// Keep the last thumbnail for a background checkpoint and hand back the end the writer
    /// waits on. None when the last capture was not a thumbnail.
    pub(crate) fn defer_thumbnail(&mut self) -> Option<(DeferredThumb, std::sync::mpsc::Receiver<Option<Readback>>)> {
        let Source::Thumb(slot) = self.source else { return None };
        debug_assert!(self.slots.pinned.is_none(), "one deferred checkpoint at a time");
        self.slots.pinned = Some(slot);
        let (pixels, receiver) = std::sync::mpsc::sync_channel(1);
        Some((DeferredThumb {
            pixels, slot, frames_left: THUMB_DEFER_FRAMES,
            #[cfg(target_os = "vita")]
            enqueues_at_capture: ENQUEUES.with(std::cell::Cell::get),
        }, receiver))
    }
    /// Release a thumbnail when the checkpoint writer refuses the submission.
    pub(crate) fn cancel_deferred(&mut self, deferred: DeferredThumb) {
        debug_assert_eq!(self.slots.pinned, Some(deferred.slot));
        self.slots.pinned = None;
    }
    /// Read a deferred thumbnail and send it to the writer. Without retirement proof
    /// (an early read, missing enqueue or a failed enqueue), wait for the GPU first.
    /// Returns the read time in milliseconds.
    pub(crate) fn send_deferred(&mut self, deferred: DeferredThumb, due: bool) -> f64 {
        let start = std::time::Instant::now();
        if !due { wait_for_thumbnail(); }
        let readback = self.thumbs[deferred.slot].as_ref().map(|t| Readback::thumbnail(t.texture.get_texture_data()));
        if self.slots.pinned == Some(deferred.slot) { self.slots.pinned = None; }
        // The writer may already have stopped; the checkpoint result reports that.
        let _ = deferred.pixels.send(readback);
        start.elapsed().as_secs_f64() * 1000.
    }
    /// Call after the world and first-person toy, before any menus/HUD/cursor.
    pub fn update(&mut self) {
        let (w, h) = macroquad::miniquad::window::screen_size();
        if w < 1. || h < 1. {
            return;
        }
        unsafe {
            {
                #[cfg(target_os = "vita")]
                crate::frame_profile::flush_boundary("flush_save_preview");
                #[cfg(target_os = "vita")]
                let _flush_profile = crate::frame_profile::span("gl_flush");
                #[cfg(target_os = "vita")]
                let _flush_site_profile = crate::frame_profile::span("flush_save_preview");

                get_internal_gl().flush();
            }
        }
        if self
            .texture
            .as_ref()
            .is_none_or(|t| t.width() != w || t.height() != h)
        {
            self.texture = Some(Texture2D::from_image(&Image::gen_image_color(
                w as u16, h as u16, BLACK,
            )));
        }
        {
            #[cfg(target_os = "vita")]
            let _hotspot = crate::frame_profile::span("save_grab_screen");
            self.texture.as_ref().unwrap().grab_screen();
        }
        self.source = Source::Full;
    }
    pub fn preview(&self) -> Option<Preview> {
        self.readback().and_then(Readback::encode)
    }

    pub(crate) fn readback(&self) -> Option<Readback> {
        match self.source {
            Source::Thumb(slot) => {
                if self.thumb_unsynced.replace(false) { wait_for_thumbnail(); }
                Some(Readback::thumbnail(self.thumbs[slot].as_ref()?.texture.get_texture_data()))
            }
            // A stock capture, or none yet: the full-frame copy, exactly as before.
            Source::Full | Source::None => Some(Readback::new(self.texture.as_ref()?.get_texture_data())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The stock encoder as it stood before `save_preview_gpu_thumb`, kept verbatim.
    fn stock_encode(frame: Image, flip: bool) -> Vec<u8> {
        let mut pixels = image::RgbaImage::from_raw(frame.width.into(), frame.height.into(), frame.bytes).unwrap();
        if flip { image::imageops::flip_vertical_in_place(&mut pixels); }
        let small = image::DynamicImage::ImageRgba8(pixels)
            .resize(320, 240, image::imageops::FilterType::Triangle)
            .to_rgb8();
        let mut jpeg = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 85)
            .encode(&small, small.width(), small.height(), image::ColorType::Rgb8).unwrap();
        jpeg
    }

    fn pattern(width: u16, height: u16) -> Image {
        let mut bytes = Vec::with_capacity(width as usize * height as usize * 4);
        for y in 0..height {
            for x in 0..width {
                bytes.extend_from_slice(&[(x * 7 % 256) as u8, (y * 5 % 256) as u8, ((x + y) % 256) as u8, 255]);
            }
        }
        Image { width, height, bytes }
    }

    #[test]
    fn stock_readback_encodes_byte_identically_with_the_thumbnail_key_off() {
        for (w, h) in [(960, 544), (640, 360), (33, 17), (32, 24), (320, 181)] {
            for flip in [false, true] {
                let stock = stock_encode(pattern(w, h), flip);
                let now = Readback::from_parts(pattern(w, h), flip).encode().unwrap();
                assert_eq!(now.jpeg, stock, "{w}x{h} flip={flip}");
            }
        }
        // The fixture path (small frame, upscaled by the stock resize) is unchanged too.
        let fixture = Readback::fixture(RED);
        assert!(!fixture.presized);
        assert_eq!(Preview::fixture(RED).image().unwrap().dimensions(), (320, 240));
    }

    #[test]
    fn thumbnail_size_is_the_stock_resize_size() {
        assert_eq!(thumbnail_size(960, 544), (320, 181));
        assert_eq!(thumbnail_size(1280, 720), (320, 180));
        assert_eq!(thumbnail_size(640, 480), (320, 240));
        for (w, h) in [(960u32, 544u32), (1280, 720), (640, 480), (800, 600), (544, 960), (3000, 100), (100, 50), (33, 17)] {
            let stock = image::DynamicImage::new_rgba8(w, h)
                .resize(320, 240, image::imageops::FilterType::Triangle);
            let stock = (stock.width(), stock.height());
            assert_eq!(thumbnail_size(w, h), stock, "{w}x{h}");
            let (tw, th) = thumbnail_size(w, h);
            assert!(tw <= 320 && th <= 240);
        }
    }

    #[test]
    fn thumbnail_readback_is_bottom_up_and_encodes_upright_without_a_resize() {
        // A GPU thumbnail reads the NDC y=-1 row (the picture bottom) first on every platform.
        let (w, h) = thumbnail_size(960, 544);
        let mut rows = Vec::new();
        for y in 0..h {
            let picture_row = h - 1 - y; // bottom-up readback
            for _ in 0..w {
                rows.extend_from_slice(if picture_row < 40 { &[255, 0, 0, 255] } else { &[0, 0, 255, 255] });
            }
        }
        let frame = Image { width: w as u16, height: h as u16, bytes: rows };
        let readback = Readback::thumbnail_from_parts(frame.clone());
        assert!(readback.flip && readback.presized);
        let preview = readback.encode().unwrap();
        let decoded = Preview::from_value(serde_json::to_value(&preview).unwrap()).unwrap().image().unwrap();
        assert_eq!(decoded.dimensions(), (320, 181), "drawn at the stock preview size, never resized");
        assert!(decoded.get_pixel(100, 10)[0] > 240, "picture top (red) on top");
        assert!(decoded.get_pixel(100, 170)[2] > 240, "picture bottom (blue) at the bottom");
        // Presized means encoded as is: the same bytes as a direct RGB8 conversion.
        let mut pixels = image::RgbaImage::from_raw(w, h, frame.bytes).unwrap();
        image::imageops::flip_vertical_in_place(&mut pixels);
        let rgb = image::DynamicImage::ImageRgba8(pixels).to_rgb8();
        let mut jpeg = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 85)
            .encode(&rgb, w, h, image::ColorType::Rgb8).unwrap();
        assert_eq!(preview.jpeg, jpeg);
    }

    #[test]
    fn an_oversized_presized_frame_still_goes_through_the_resize() {
        let preview = Preview::encode_with(pattern(640, 360), true, true).unwrap();
        assert_eq!(preview.image().unwrap().dimensions(), (320, 180));
    }

    #[test]
    fn a_capture_never_draws_into_the_pinned_thumbnail() {
        let mut slots = ThumbSlots::default();
        assert_eq!(slots.next(), 0);
        slots.current = Some(0);
        assert_eq!(slots.next(), 0, "unpinned: reuse the same target");
        slots.pinned = Some(0);
        assert_eq!(slots.next(), 1, "the deferred checkpoint keeps slot 0");
        slots.current = Some(1);
        assert_eq!(slots.next(), 1);
        slots.pinned = Some(1);
        assert_eq!(slots.next(), 0);
        slots.pinned = None;
        assert_eq!(slots.next(), 1);
        assert_eq!(ThumbSlots { current: None, pinned: Some(0) }.next(), 1);
    }

    #[test]
    fn refusing_a_checkpoint_unpins_the_thumbnail_and_closes_the_channel() {
        let mut frame = Frame { source: Source::Thumb(0), ..Frame::default() };
        frame.slots.current = Some(0);
        let (deferred, pixels) = frame.defer_thumbnail().unwrap();
        assert_eq!(frame.slots.next(), 1);
        frame.cancel_deferred(deferred);
        assert!(pixels.recv().is_err());
        assert_eq!(frame.slots.next(), 0);
        assert!(frame.defer_thumbnail().is_some());
    }

    #[test]
    fn a_deferred_thumbnail_becomes_due_after_two_frames() {
        let (pixels, receiver) = std::sync::mpsc::sync_channel(1);
        let mut deferred = DeferredThumb {
            pixels,
            slot: 0,
            frames_left: THUMB_DEFER_FRAMES,
            #[cfg(target_os = "vita")]
            enqueues_at_capture: ENQUEUES.with(std::cell::Cell::get),
        };
        // Loop tops of frames N+1 and N+2 wait; N+3 reads.
        assert!(!deferred.tick());
        assert!(!deferred.tick());
        assert!(deferred.tick());
        // Dropping an unsent deferral closes the channel: the writer stops waiting.
        drop(deferred);
        assert!(receiver.recv().is_err());
    }

    #[test]
    fn key_off_preview_only_profiles_the_stock_capture() {
        let source = include_str!("viewer.rs");
        let thumb = source.split_once("let thumb_captured = preview_capture").unwrap().1;
        let (guard, _) = thumb.split_once("let _profile = crate::frame_profile::span(\"save_preview\")").unwrap();
        assert!(guard.contains("&& crate::render::vita_renderer::config().save_preview_gpu_thumb && {"),
            "key-off must short-circuit before opening the optional preview span");
        let stock = source.split_once("if preview_capture && !thumb_captured {").unwrap().1;
        assert!(stock.trim_start().starts_with("let _profile = crate::frame_profile::span(\"save_preview\")"));
        let retained = include_str!("viewer/lag_frame.rs");
        let capture = retained.split_once("let thumb_captured = tail.preview_capture").unwrap().1;
        let guard = capture.split_once("&& save_frame.capture_thumbnail(").unwrap().0;
        assert_eq!(guard.trim(), "&& crate::render::vita_renderer::config().save_preview_gpu_thumb");
    }

    #[test]
    fn missing_or_failed_display_enqueues_require_gpu_sync() {
        let capture = DisplayEnqueues { accepted: u32::MAX, rejected: 15 };
        let mut enqueues = capture;
        enqueues.record(0);
        enqueues.record(0);
        assert!(!enqueues.retired_since(capture), "two enqueues cannot retire a two-slot queue");
        enqueues.record(-1);
        assert!(!enqueues.retired_since(capture), "a rejected third enqueue is not retirement");
        enqueues.record(0);
        assert!(!enqueues.retired_since(capture), "the capture's own enqueue may have failed");
        let mut clean = capture;
        for _ in 0..3 { clean.record(0); }
        assert!(clean.retired_since(capture), "three accepted entries prove retirement across counter wrap");
    }

    #[test]
    fn the_viewer_flushes_a_deferred_thumbnail_before_every_wait_and_submission() {
        let source = include_str!("viewer.rs");
        let body = source.split_once("macro_rules! settle_checkpoint").unwrap().1;
        let (flush, finish) = (body.find("flush_deferred_thumb!($wait);").unwrap(),
                              body.find("finish_checkpoint_unretained(").unwrap());
        assert!(flush < finish, "quit, load, retry and saves wait with a flush first");
        let ending = source.split_once("if matches!(due, Due::Ending) {").unwrap().1;
        let ending = ending.split_once("mouse_look.release()").unwrap().0;
        assert!(ending.contains("|| settle_checkpoint!(true)"), "the ending uses the same flush before waiting");
        let submit = source.find("macro_rules! submit_checkpoint").unwrap();
        assert!(source[submit..submit + 300].contains("flush_deferred_thumb!(true);"), "a new submission never waits on the busy writer");
        assert!(source.find("let mut deferred_thumb").unwrap() > source.find("let checkpoint_writer = start_checkpoint_writer").unwrap(),
            "dropped before the writer, so an early return closes the channel instead of hanging the join");
        assert!(source.matches("finish_checkpoint!(true)").count() >= 10);
    }
    #[test]
    fn vita_double_readback_is_upright_at_every_scale_and_off_restores_j10() {
        for scale in [0.25, 0.5, 0.75, 1.] {
            for vita in [false, true] {
                for setting in ["auto", "on", "off"] {
                    // Upright default framebuffer: red top, blue bottom. GL
                    // texture readback is bottom-up on desktop; the pinned
                    // Vita copy/read pair has already canceled its inversions.
                    let mut source = image::RgbaImage::new(64, 48);
                    for (x, y, pixel) in source.enumerate_pixels_mut() {
                        *pixel = image::Rgba(if y < 24 { [255,0,0,255] } else { [0,0,255,255] });
                        let _ = x;
                    }
                    if !vita { image::imageops::flip_vertical_in_place(&mut source); }
                    let preview = Preview::encode_oriented(Image {
                        width: 64, height: 48, bytes: source.into_raw(),
                    }, flip_readback(vita, setting)).unwrap();
                    let decoded = preview.image().unwrap();
                    let top = decoded.get_pixel(10, 5);
                    let bottom = decoded.get_pixel(10, decoded.height()-6);
                    let legacy_inverted = vita && setting == "off";
                    assert!(top[if legacy_inverted {2} else {0}] > 240, "scale={scale} vita={vita} setting={setting}");
                    assert!(bottom[if legacy_inverted {0} else {2}] > 240);
                }
            }
        }
    }
    #[test]
    fn preview_preserves_aspect_and_corrects_gl_orientation() {
        let mut bytes = Vec::new();
        for y in 0..360 {
            for _ in 0..640 {
                bytes.extend_from_slice(if y < 180 {
                    &[0, 0, 255, 255]
                } else {
                    &[255, 0, 0, 255]
                });
            }
        }
        let preview = Readback::new(Image {
            width: 640,
            height: 360,
            bytes,
        })
        .encode()
        .unwrap();
        let saved = serde_json::to_value(&preview).unwrap();
        let decoded = Preview::from_value(saved).unwrap().image().unwrap();
        assert_eq!(decoded.dimensions(), (320, 180));
        assert!(decoded.get_pixel(100, 20)[0] > 240);
        assert!(decoded.get_pixel(100, 160)[2] > 240);
        assert!(Preview::from_value(serde_json::json!({"jpeg": [1,2,3]}))
            .unwrap()
            .image()
            .is_err());
        assert!(Preview::from_value(serde_json::json!("bad preview")).is_none());
    }
}
