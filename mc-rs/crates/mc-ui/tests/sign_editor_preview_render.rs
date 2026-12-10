//! The sign editor's tile preview, drawn through the real UI pipeline and read back.
//!
//! `GuiEditSign.drawScreen` draws the edited `TileEntitySign` with `TileEntitySignRenderer`, so
//! the screen shows the sign model straight on. The board's front face carries the 24x12 front
//! region of `textures/entity/sign.png` (texels 2..26 x 2..14), whole and unmirrored; a standing
//! sign also shows its stick's front (texels 2..4 x 16..30) under the board. Every orientation
//! gives the same picture, because the editor's metadata rotation and the renderer's opposite
//! rotation cancel: only standing against wall changes the layout.
//!
//! The model is drawn as GL quads. A face handed to the UI as two triangles that do not tile it
//! loses part of itself, and with back-face culling the back face shows through the hole. So
//! these tests compare every framebuffer pixel inside each front face with the texel vanilla's
//! affine mapping puts there (pixels within a hair of a texel edge are skipped), and require
//! everything outside the model to stay the clear colour. 1.7.10's editor and renderer use the
//! same matrices and model, so the check runs in both modes.
//!
//! With `MC_SIGN_PNG_DIR=<dir>` every case is also saved as a picture of the whole editor
//! (`sign-<case>.png`). The tests skip (loudly) without a wgpu adapter or the 1.8.9 jar.

use std::path::{Path, PathBuf};

use mc_assets::{Language, ResourceLocation, ResourceManager, ZipResourcePack};
use mc_math::BlockPos;
use mc_render::{Camera, Gpu, GpuOptions, PhaseList, PhaseOrder, RenderError};
use mc_ui::font::{FontData, FontRenderer};
use mc_ui::screen_stack::ScreenCtx;
use mc_ui::screens::common::draw_world_background;
use mc_ui::screens::sign::{EditSignScreen, SignPreviewKind, SIGN_TEXTURE};
use mc_ui::widget::{draw_centered_string, DrawList, ScaledResolution, UiPhase};
use mc_version::GameVersion;

const W: u32 = 854;
const H: u32 = 480;
/// GUI scale 2: one GUI pixel is 2x2 framebuffer pixels, a sign texel about 7.8 of them.
const GUI_SCALE: u32 = 2;
const CLEAR: [u8; 4] = [0, 0, 0, 255];

fn gpu() -> Option<Gpu> {
    match Gpu::headless(
        W,
        H,
        GpuOptions {
            vsync: false,
            sample_count: 1,
            low_power: false,
        },
    ) {
        Ok(g) => Some(g),
        Err(RenderError::NoAdapter) => {
            eprintln!("SKIP: no wgpu adapter available on this machine");
            None
        }
        Err(e) => panic!("headless context creation failed: {e}"),
    }
}

fn jars_dir() -> Option<PathBuf> {
    if let Ok(dir) = std::env::var("MC_JARS_DIR") {
        let p = PathBuf::from(dir);
        return p.is_dir().then_some(p);
    }
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).ancestors().nth(3)?;
    let p = root.join("MCP-919-main").join("jars");
    p.is_dir().then_some(p)
}

fn assets() -> Option<ResourceManager> {
    let jar = jars_dir()?.join("versions").join("1.8.9").join("1.8.9.jar");
    if !jar.is_file() {
        return None;
    }
    let mut rm = ResourceManager::new();
    rm.push_pack(Box::new(ZipResourcePack::open(&jar).ok()?));
    Some(rm)
}

/// `sign.png` decoded to RGBA.
struct Texture {
    rgba: Vec<u8>,
    width: u32,
}

impl Texture {
    fn load(rm: &ResourceManager) -> Self {
        let bytes = rm
            .load(&ResourceLocation::minecraft(SIGN_TEXTURE))
            .expect("sign.png");
        let img = image::load_from_memory_with_format(&bytes, image::ImageFormat::Png)
            .expect("decode sign.png")
            .to_rgba8();
        assert_eq!((img.width(), img.height()), (64, 32));
        Self {
            width: img.width(),
            rgba: img.into_raw(),
        }
    }

    fn texel(&self, u: f32, v: f32) -> [u8; 4] {
        let (x, y) = (u.floor() as u32, v.floor() as u32);
        let i = ((y * self.width + x) * 4) as usize;
        [
            self.rgba[i],
            self.rgba[i + 1],
            self.rgba[i + 2],
            self.rgba[i + 3],
        ]
    }
}

fn pixel(px: &[u8], x: u32, y: u32) -> [u8; 4] {
    let i = ((y * W + x) * 4) as usize;
    [px[i], px[i + 1], px[i + 2], px[i + 3]]
}

fn lang() -> Language {
    let mut lang = Language::new("en_US");
    lang.insert("sign.edit", "Edit sign message");
    lang.insert("gui.done", "Done");
    lang
}

fn ctx() -> ScreenCtx {
    let resolution = ScaledResolution::new(W, H, GUI_SCALE as i32, false);
    assert_eq!(resolution.scale_factor(), GUI_SCALE as i32);
    ScreenCtx::new(resolution, 0.0)
}

/// One front face as vanilla puts it on screen.
struct Face {
    name: &'static str,
    /// Left, top, right, bottom in GUI pixels.
    rect: [f32; 4],
    /// The front region's texels: u at the left edge, v at the top, u at the right, v at the
    /// bottom.
    front: [f32; 4],
    /// The back face's region as it lines up behind the front: mirrored left to right.
    back: [f32; 4],
}

/// Where vanilla's matrices put the front faces, for a GUI `width`.
///
/// `GuiEditSign`: translate(width / 2, 0, 50), scale(-93.75), rotate 180 about y, the metadata
/// rotation, translate(0, -1.0625, 0). The renderer at (-0.5, -0.75, -0.5) adds
/// (0.5, 0.75 * 2/3, 0.5), the opposite rotation, for a wall sign translate(0, -0.3125, -0.4375),
/// then scale(2/3, -2/3, -2/3) and the model's 1/16. One model pixel is therefore
/// 93.75 * 2/3 / 16 = 3.90625 GUI pixels, and model (x, y) lands at
/// (width / 2 + 3.90625 x, 3.90625 y + 93.75 * 1.3125) for a standing sign, 93.75 * 0.3125
/// lower for a wall sign.
fn expected_faces(kind: SignPreviewKind, gui_width: i32) -> Vec<Face> {
    let centre = (gui_width / 2) as f32;
    let unit = 93.75 * (2.0 / 3.0) / 16.0;
    let y0 = if kind.is_standing() {
        93.75 * 1.3125
    } else {
        93.75 * (1.3125 + 0.3125)
    };
    let rect = |x1: f32, y1: f32, x2: f32, y2: f32| {
        [
            centre + unit * x1,
            y0 + unit * y1,
            centre + unit * x2,
            y0 + unit * y2,
        ]
    };
    // ModelSign: the board is addBox(-12, -14, -1, 24, 12, 2) at texture (0, 0), the stick
    // addBox(-1, -2, -1, 2, 14, 2) at texture (0, 14). ModelBox's front face (quad 4) spans
    // u tx+d..tx+d+w, v ty+d..ty+d+h; its back face (quad 5) u tx+2d+w..tx+2d+2w.
    let mut faces = vec![Face {
        name: "board",
        rect: rect(-12.0, -14.0, 12.0, -2.0),
        front: [2.0, 2.0, 26.0, 14.0],
        back: [52.0, 2.0, 28.0, 14.0],
    }];
    if kind.is_standing() {
        faces.push(Face {
            name: "stick",
            rect: rect(-1.0, -2.0, 1.0, 12.0),
            front: [2.0, 16.0, 4.0, 30.0],
            back: [8.0, 16.0, 6.0, 30.0],
        });
    }
    faces
}

/// Within `EDGE` texels of a texel boundary, rasterisation rounding may pick either texel.
fn near_texel_edge(t: f32) -> bool {
    const EDGE: f32 = 0.04;
    let f = t - t.floor();
    !(EDGE..=1.0 - EDGE).contains(&f)
}

/// Every pixel inside each face shows its front texel; everything outside stays clear.
fn assert_front_faces(px: &[u8], sign: &Texture, faces: &[Face], case: &str) {
    let scale = GUI_SCALE as f32;
    let inside = |face: &Face, gx: f32, gy: f32, margin: f32| {
        let [l, t, r, b] = face.rect;
        gx > l + margin && gx < r - margin && gy > t + margin && gy < b - margin
    };
    let half_pixel = 0.5 / scale;
    let mut report = String::new();
    let mut failed = false;
    for face in faces {
        let [l, t, r, b] = face.rect;
        let (mut compared, mut wrong, mut wrong_back, mut wrong_lower_right) = (0, 0, 0, 0);
        let mut first_wrong = None;
        for fy in (t * scale).floor() as u32..=(b * scale).ceil() as u32 {
            for fx in (l * scale).floor() as u32..=(r * scale).ceil() as u32 {
                let (gx, gy) = ((fx as f32 + 0.5) / scale, (fy as f32 + 0.5) / scale);
                if !inside(face, gx, gy, half_pixel) {
                    continue;
                }
                let (sx, sy) = ((gx - l) / (r - l), (gy - t) / (b - t));
                let [u0, v0, u1, v1] = face.front;
                let (u, v) = (u0 + (u1 - u0) * sx, v0 + (v1 - v0) * sy);
                if near_texel_edge(u) || near_texel_edge(v) {
                    continue;
                }
                compared += 1;
                let got = pixel(px, fx, fy);
                let expected = sign.texel(u, v);
                if got == expected {
                    continue;
                }
                wrong += 1;
                let [bu0, _, bu1, _] = face.back;
                let back_u = bu0 + (bu1 - bu0) * sx;
                if !near_texel_edge(back_u) && got == sign.texel(back_u, v) && got != expected {
                    wrong_back += 1;
                }
                if sx + sy > 1.0 {
                    wrong_lower_right += 1;
                }
                first_wrong.get_or_insert((fx, fy, got, expected));
            }
        }
        report.push_str(&format!(
            "\n  {case} {}: {compared} pixels compared, {wrong} wrong ({wrong_lower_right} of \
             them below the bottom-left to top-right diagonal, {wrong_back} showing the \
             mirrored back-face texel); first wrong: {first_wrong:?}",
            face.name
        ));
        let area = (r - l) * (b - t) * scale * scale;
        if wrong > 0 || (compared as f32) < area * 0.75 {
            failed = true;
        }
    }

    let mut stray = 0;
    let mut first_stray = None;
    for fy in 0..H {
        for fx in 0..W {
            let (gx, gy) = ((fx as f32 + 0.5) / scale, (fy as f32 + 0.5) / scale);
            if faces.iter().any(|face| inside(face, gx, gy, -2.0 / scale)) {
                continue;
            }
            let got = pixel(px, fx, fy);
            if got != CLEAR {
                stray += 1;
                first_stray.get_or_insert((fx, fy, got));
            }
        }
    }
    if stray > 0 {
        failed = true;
        report.push_str(&format!(
            "\n  {case}: {stray} pixels drawn outside the front faces; first: {first_stray:?}"
        ));
    }
    assert!(
        !failed,
        "the sign preview does not show vanilla's front faces:{report}"
    );
    eprintln!("{case}: ok{report}");
}

/// Draw `screen`'s preview alone (the check) or the whole editor over a stand-in world (the
/// picture), render it, and hand back the framebuffer.
fn render(
    gpu: &mut Gpu,
    rm: &ResourceManager,
    font: &mut FontRenderer,
    screen: &mut EditSignScreen,
    whole_editor: bool,
) -> Vec<u8> {
    let ctx = ctx();
    let lang = lang();
    let mut list = DrawList::new();
    if whole_editor {
        list.rect(0, 0, ctx.width, ctx.height, 0xFF6A_8CAF);
        draw_world_background(&mut list, ctx.width, ctx.height, true);
        draw_centered_string(
            &mut list,
            font,
            lang.tr("sign.edit"),
            ctx.width / 2,
            40,
            0xFF_FFFF,
        );
    }
    screen.init(&ctx, &lang);
    screen.draw_preview(&mut list, font, ctx.width);
    if whole_editor {
        screen.done_button_mut().draw(&mut list, font, -1, -1);
    }

    let mut phase = UiPhase::new(gpu, W, H, GUI_SCALE as i32, false);
    phase.renderer.upload_ascii_font(gpu, font.data());
    let missing = phase.renderer.ensure_list_textures(gpu, rm, &list);
    assert!(missing.is_empty(), "textures did not load: {missing:?}");
    phase.submit(list);
    let mut phases = PhaseList::new();
    phases.clear_color = wgpu::Color::BLACK;
    phases.insert(PhaseOrder::UI, Box::new(phase));
    let frame = gpu.acquire().expect("acquire offscreen frame");
    phases.render(gpu, frame.view(), &Camera::default(), 0.0);
    gpu.read_pixels().expect("readback")
}

fn save(px: &[u8], case: &str) {
    if let Some(dir) = std::env::var_os("MC_SIGN_PNG_DIR") {
        let path = PathBuf::from(dir).join(format!("sign-{case}.png"));
        image::save_buffer(&path, px, W, H, image::ExtendedColorType::Rgba8)
            .unwrap_or_else(|e| panic!("save {}: {e}", path.display()));
        eprintln!("saved {}", path.display());
    }
}

fn label(kind: SignPreviewKind) -> String {
    match kind {
        SignPreviewKind::Standing { metadata } => format!("standing-{metadata}"),
        SignPreviewKind::Wall { metadata } => format!("wall-{metadata}"),
    }
}

/// Every standing and wall orientation the editor can be opened on, plus the wall branch vanilla
/// takes for a tile fabricated at a block that is not a sign (metadata of whatever is there).
fn every_kind() -> Vec<SignPreviewKind> {
    let mut kinds: Vec<_> = (0..16).map(SignPreviewKind::standing).collect();
    kinds.extend([2, 3, 4, 5, 0, 1].map(SignPreviewKind::wall));
    kinds
}

/// The diagonal seam: half of the board's front face missing, the mirrored back face showing
/// through it. Every orientation, lines empty and the caret blinked off so that only the model
/// is drawn.
#[test]
fn the_editor_shows_the_whole_front_face_of_every_sign_orientation() {
    let Some(mut gpu) = gpu() else { return };
    let Some(rm) = assets() else {
        eprintln!("SKIP: 1.8.9.jar not found");
        return;
    };
    let sign = Texture::load(&rm);
    let mut font = FontRenderer::new(FontData::load(&rm).expect("font data"), false, false);
    let gui_width = ctx().width;
    // 1.7.10's GuiEditSign and sign renderer draw the model with the same matrices.
    for version in [GameVersion::V1_8_9, GameVersion::V1_7_10] {
        for kind in every_kind() {
            let mut screen = EditSignScreen::new(BlockPos::new(0, 64, 0), Default::default());
            screen.set_game_version(version);
            screen.set_preview_kind(kind);
            // `updateCounter / 6 % 2 == 1`: no caret, so nothing but the model is drawn.
            for _ in 0..6 {
                screen.tick();
            }
            assert_eq!(screen.line_being_edited(), -1);
            let px = render(&mut gpu, &rm, &mut font, &mut screen, false);
            let case = format!("{version:?} {}", label(kind));
            assert_front_faces(&px, &sign, &expected_faces(kind, gui_width), &case);
        }
    }
}

/// Pictures of the whole editor, the way a player sees it: empty lines with the caret on line
/// one, and four filled lines with the caret on line two. Each case names the block at the
/// sign's position, as the client's draw does: 63 is a standing sign, 68 a wall sign, and air
/// stands for a tile the server's S36 had to fabricate. Saved under `MC_SIGN_PNG_DIR`; the
/// assertion is that the text lands on the board.
#[test]
fn the_whole_editor_draws_its_text_on_the_board() {
    let Some(mut gpu) = gpu() else { return };
    let Some(rm) = assets() else {
        eprintln!("SKIP: 1.8.9.jar not found");
        return;
    };
    let mut font = FontRenderer::new(FontData::load(&rm).expect("font data"), false, false);
    let gui_width = ctx().width;
    let filled = || {
        [
            "Line one".to_owned(),
            "Enter a name".to_owned(),
            "^^^^^^^^^^".to_owned(),
            "for the shop".to_owned(),
        ]
    };
    // (case, block id and metadata at the sign's position, filled lines, the branch expected)
    let cases = [
        (
            "standing-0-empty",
            (63, 0),
            false,
            SignPreviewKind::standing(0),
        ),
        (
            "standing-0-filled",
            (63, 0),
            true,
            SignPreviewKind::standing(0),
        ),
        (
            "standing-6-filled",
            (63, 6),
            true,
            SignPreviewKind::standing(6),
        ),
        ("wall-2-empty", (68, 2), false, SignPreviewKind::wall(2)),
        ("wall-3-filled", (68, 3), true, SignPreviewKind::wall(3)),
        ("wall-4-empty", (68, 4), false, SignPreviewKind::wall(4)),
        ("wall-5-filled", (68, 5), true, SignPreviewKind::wall(5)),
        (
            "fabricated-air-empty",
            (0, 0),
            false,
            SignPreviewKind::wall(0),
        ),
        (
            "fabricated-air-filled",
            (0, 0),
            true,
            SignPreviewKind::wall(0),
        ),
        (
            "v1710-standing-4-filled",
            (63, 4),
            true,
            SignPreviewKind::standing(4),
        ),
        (
            "v1710-wall-2-empty",
            (68, 2),
            false,
            SignPreviewKind::wall(2),
        ),
    ];
    for (case, (block, metadata), lines, kind) in cases {
        let rows = if lines { filled() } else { Default::default() };
        let mut screen = EditSignScreen::new(BlockPos::new(0, 64, 0), rows);
        if case.starts_with("v1710") {
            screen.set_game_version(GameVersion::V1_7_10);
        }
        screen.set_preview_block(block, metadata);
        assert_eq!(screen.preview_kind(), kind, "{case}");
        if lines {
            // The caret on the second line, as after one press of Down.
            screen.key_typed(None, mc_ui::widget::keys::DOWN, &font);
        }
        let px = render(&mut gpu, &rm, &mut font, &mut screen, true);
        save(&px, case);

        // Text is black (colour 0) on a board whose texels are all light wood.
        let board = &expected_faces(kind, gui_width)[0];
        let scale = GUI_SCALE as f32;
        let [l, t, r, b] = board.rect;
        let mut black = 0;
        for fy in (t * scale).ceil() as u32..(b * scale).floor() as u32 {
            for fx in (l * scale).ceil() as u32..(r * scale).floor() as u32 {
                if pixel(&px, fx, fy)[..3] == [0, 0, 0] {
                    black += 1;
                }
            }
        }
        assert!(
            black > 20,
            "{case}: no text drawn on the board ({black} black pixels)"
        );
    }
}
