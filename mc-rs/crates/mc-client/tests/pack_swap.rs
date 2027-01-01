//! Changing resource packs while the game goes on (`app/pack_swap.rs`), drawn through the GPU.
//!
//! Its own binary: the baked models are process-wide, and these tests count their generations.

mod common;
mod stored_zip;

use std::time::{Duration, Instant};

use common::{config, gpu, pump_no_tick};
use mc_client::app::assets::{
    activate_server_resource_pack, clear_active_server_resource_pack, server_resource_pack_dir,
};
use mc_client::app::Client;
use mc_render::{Camera, Gpu, PhaseList};

const WIDTH: u32 = 320;
const HEIGHT: u32 = 240;
const PINK: [u8; 3] = [254, 1, 254];
const MAGENTA: [u8; 3] = [255, 0, 255];

/// One test at a time: the baked models belong to the process.
static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());

struct Rig {
    client: Client,
    phases: PhaseList,
    camera: Camera,
    gpu: Gpu,
    packs: tempfile::TempDir,
    _game: tempfile::TempDir,
    _one: std::sync::MutexGuard<'static, ()>,
}

impl Rig {
    fn new() -> Option<Rig> {
        let one = ONE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let gpu = gpu(WIDTH, HEIGHT)?;
        let game = tempfile::tempdir().expect("tempdir");
        let packs = tempfile::tempdir().expect("packs");
        let Some(mut config) = config(game.path(), "Dev") else {
            eprintln!("skip: no vanilla jar in this checkout");
            return None;
        };
        config.resource_pack_dir = packs.path().to_path_buf();
        let mut client = Client::new(config, &mut |_, _| {}).expect("start");
        common::vanilla_title_screen(&mut client);
        let mc_client::app::driver::Ui::MainMenu(menu) = &mut client.ui else {
            panic!("the game starts on the title screen");
        };
        menu.splash.clear();
        let mut phases = PhaseList::new();
        client.install(&gpu, &mut phases, WIDTH, HEIGHT);
        let mut rig = Rig {
            client,
            phases,
            camera: Camera::default(),
            gpu,
            packs,
            _game: game,
            _one: one,
        };
        rig.picture();
        Some(rig)
    }

    fn frame(&mut self) {
        self.client.change_packs(&self.gpu, &mut self.phases);
        pump_no_tick(
            &mut self.client,
            &mut self.gpu,
            &mut self.phases,
            &mut self.camera,
        );
    }

    /// Two more frames, and the last one's pixels.
    fn picture(&mut self) -> Vec<u8> {
        self.frame();
        self.frame();
        self.gpu.read_pixels().expect("readback")
    }

    fn select(&mut self, names: &[&str]) {
        self.client.settings.resource_packs = names.iter().map(|&name| name.to_owned()).collect();
        self.client.schedule_pack_reload();
    }

    /// Draw frames until the change is done; the pictures of the time before.
    fn finish(&mut self) -> usize {
        let deadline = Instant::now() + Duration::from_secs(120);
        let mut frames = 0;
        while self.client.is_changing_packs() {
            assert!(Instant::now() < deadline, "the packs never arrived");
            self.frame();
            frames += 1;
            std::thread::sleep(Duration::from_millis(2));
        }
        frames
    }

    fn atlas_texels(&self, rgb: [u8; 3]) -> usize {
        let texels = self.client.assets.atlas.texture.chunks_exact(4);
        texels.filter(|texel| texel[..3] == rgb).count()
    }

    /// A folder pack whose stone and title wordmark are one flat colour.
    fn write_pack(&self, name: &str, rgb: [u8; 3]) -> std::path::PathBuf {
        let pack = self.packs.path().join(name);
        let blocks = pack.join("assets/minecraft/textures/blocks");
        let title = pack.join("assets/minecraft/textures/gui/title");
        std::fs::create_dir_all(&blocks).expect("mkdir blocks");
        std::fs::create_dir_all(&title).expect("mkdir title");
        std::fs::write(
            pack.join("pack.mcmeta"),
            br#"{"pack":{"pack_format":1,"description":"repaint"}}"#,
        )
        .expect("mcmeta");
        let flat = |side| {
            image::RgbaImage::from_pixel(side, side, image::Rgba([rgb[0], rgb[1], rgb[2], 255]))
        };
        flat(16).save(blocks.join("stone.png")).expect("stone.png");
        flat(256)
            .save(title.join("minecraft.png"))
            .expect("minecraft.png");
        pack
    }
}

/// How many bytes differ, instead of printing two whole pictures.
fn differing(a: &[u8], b: &[u8]) -> usize {
    assert_eq!(a.len(), b.len());
    a.iter().zip(b).filter(|(a, b)| a != b).count()
}

/// The game is drawn with the old packs until the new ones are ready, the bar says that they are
/// on their way, and then the picture is the one a reload inside one frame gives.
#[test]
fn the_game_goes_on_with_the_old_packs_until_the_new_ones_are_ready() {
    let Some(mut rig) = Rig::new() else {
        return;
    };
    let before = rig.picture();
    rig.write_pack("Repaint", MAGENTA);
    let generation = mc_assets::model::installed_generation();

    rig.select(&["Repaint"]);
    rig.frame();
    assert!(rig.client.is_changing_packs());
    let old = rig.gpu.read_pixels().expect("readback");
    assert_eq!(
        differing(&before, &old),
        0,
        "the old packs, and no bar for a change that is quick"
    );

    let mut bars = 0;
    let started = Instant::now();
    while rig.client.is_changing_packs() {
        assert!(started.elapsed() < Duration::from_secs(120));
        assert_eq!(
            mc_assets::model::installed_generation(),
            generation,
            "nothing is published while the packs are read"
        );
        assert_eq!(rig.atlas_texels(MAGENTA), 0);
        rig.frame();
        if !rig.client.is_changing_packs() {
            break;
        }
        let picture = rig.gpu.read_pixels().expect("readback");
        let end_of_the_bar = 4 * ((HEIGHT - 5) * WIDTH + WIDTH - 5) as usize;
        let texel = &picture[end_of_the_bar..end_of_the_bar + 3];
        bars += usize::from(texel == [0x80, 0x80, 0x80] || texel == [0x80, 0xFF, 0x80]);
    }
    println!("{bars} pictures with the bar in {:?}", started.elapsed());
    assert!(bars > 0, "the bar is drawn while a change takes its time");
    assert_eq!(mc_assets::model::installed_generation(), generation + 1);
    assert!(rig.atlas_texels(MAGENTA) >= 256);
    let new = rig.picture();
    assert!(differing(&before, &new) > 1_000);

    // The same packs again, inside one frame.
    rig.client
        .reload_resource_packs(Some(&rig.gpu), Some(&mut rig.phases), &mut |_, _| {})
        .expect("reload");
    let at_once = rig.picture();
    assert_eq!(differing(&new, &at_once), 0);

    // And back.
    rig.select(&[]);
    rig.frame();
    rig.finish();
    assert_eq!(rig.atlas_texels(MAGENTA), 0);
    let back = rig.picture();
    assert_eq!(differing(&before, &back), 0);
}

/// A change asked for while another is on its way replaces it: the first one never shows.
#[test]
fn a_second_change_takes_the_place_of_the_first() {
    let Some(mut rig) = Rig::new() else {
        return;
    };
    rig.write_pack("First", PINK);
    rig.write_pack("Second", MAGENTA);
    let generation = mc_assets::model::installed_generation();
    rig.select(&["First"]);
    rig.frame();
    assert!(rig.client.is_changing_packs());
    rig.select(&["Second"]);
    rig.frame();
    rig.finish();
    assert_eq!(rig.atlas_texels(PINK), 0);
    assert!(rig.atlas_texels(MAGENTA) >= 256);
    assert_eq!(
        mc_assets::model::installed_generation(),
        generation + 1,
        "only the second one was ever put in place"
    );
}

/// The new render stack is built for one window size and one GUI scale over many frames. When
/// they change on the way it is built again, and the picture is the one a reload inside one frame
/// gives.
#[test]
fn another_gui_scale_on_the_way_builds_the_new_stack_again() {
    let Some(mut rig) = Rig::new() else {
        return;
    };
    rig.write_pack("Repaint", MAGENTA);
    rig.client.settings.gui_scale = 1;
    rig.select(&["Repaint"]);
    rig.frame();
    let started = Instant::now();
    let mut scales = 0;
    let mut next = Duration::ZERO;
    while rig.client.is_changing_packs() {
        assert!(started.elapsed() < Duration::from_secs(240));
        // At other stages each time: while the packs are read, and while the stack is built.
        if scales < 6 && started.elapsed() > next {
            scales += 1;
            next = started.elapsed() + Duration::from_millis(400 * scales);
            rig.client.settings.gui_scale = 1 + (scales % 2) as i32;
        }
        rig.frame();
        std::thread::sleep(Duration::from_millis(2));
    }
    println!("{scales} scales in {:?}", started.elapsed());
    assert!(scales > 0);
    assert!(rig.atlas_texels(MAGENTA) >= 256);
    let new = rig.picture();
    rig.client
        .reload_resource_packs(Some(&rig.gpu), Some(&mut rig.phases), &mut |_, _| {})
        .expect("reload");
    let at_once = rig.picture();
    assert_eq!(differing(&new, &at_once), 0);
}

/// java: `Minecraft.refreshResources`' `catch (RuntimeException)`: a pack that cannot be used
/// clears the selection, and the default packs are loaded and saved.
#[test]
fn a_broken_pack_leaves_the_default_packs() {
    let Some(mut rig) = Rig::new() else {
        return;
    };
    let before = rig.picture();
    let pack = rig.write_pack("Broken", MAGENTA);
    let font = pack.join("assets/minecraft/textures/font");
    std::fs::create_dir_all(&font).expect("mkdir font");
    std::fs::write(font.join("ascii.png"), b"no picture").expect("ascii.png");
    rig.select(&["Broken"]);
    rig.frame();
    rig.finish();
    assert!(rig.client.settings.resource_packs.is_empty());
    assert_eq!(rig.atlas_texels(MAGENTA), 0);
    let after = rig.picture();
    assert_eq!(differing(&before, &after), 0);

    // A pack that is gone by the time it is read is as harmless.
    let gone = rig.write_pack("Gone", MAGENTA);
    std::fs::remove_dir_all(gone).expect("remove");
    rig.select(&["Gone"]);
    rig.frame();
    rig.finish();
    let after = rig.picture();
    assert_eq!(differing(&before, &after), 0);
}

/// A server's pack that arrives or goes while a change is on its way: the packs that are in place
/// in the end are the ones selected last, whatever the first change had read.
#[test]
fn a_servers_pack_arrives_and_goes_during_a_change() {
    const HASH: &str = "0123456789abcdef0123456789abcdef01234567";
    let Some(mut rig) = Rig::new() else {
        return;
    };
    rig.write_pack("Mine", PINK);
    let stone = image::RgbaImage::from_pixel(16, 16, image::Rgba([255, 0, 255, 255]));
    let mut png = std::io::Cursor::new(Vec::new());
    stone
        .write_to(&mut png, image::ImageFormat::Png)
        .expect("encode");
    let zip = stored_zip::stored_zip(&[
        (
            "pack.mcmeta",
            br#"{"pack":{"pack_format":1,"description":"x"}}"#.to_vec(),
        ),
        (
            "assets/minecraft/textures/blocks/stone.png",
            png.into_inner(),
        ),
    ]);
    let folder = server_resource_pack_dir(&rig.client.config);
    std::fs::create_dir_all(&folder).expect("server pack folder");
    std::fs::write(folder.join(HASH), zip).expect("server pack");

    for frames in [1, 20] {
        rig.select(&["Mine"]);
        for _ in 0..frames {
            rig.frame();
        }
        activate_server_resource_pack(&rig.client.config, HASH).expect("activate");
        rig.client.schedule_pack_reload();
        rig.frame();
        rig.finish();
        assert!(rig.atlas_texels(MAGENTA) >= 256, "the server's stone");
        assert_eq!(rig.atlas_texels(PINK), 0, "is above the player's");

        rig.client.schedule_pack_reload();
        for _ in 0..frames {
            rig.frame();
        }
        assert!(clear_active_server_resource_pack(&rig.client.config));
        rig.client.schedule_pack_reload();
        rig.frame();
        rig.finish();
        assert_eq!(rig.atlas_texels(MAGENTA), 0, "the server's stone is gone");
        assert!(rig.atlas_texels(PINK) >= 256);
    }
}

/// An export counts frames. One that begins while a change is on its way has the new packs from
/// its first frame on.
#[test]
fn an_export_that_begins_during_a_change_has_the_new_packs_at_once() {
    let Some(mut rig) = Rig::new() else {
        return;
    };
    rig.write_pack("Repaint", MAGENTA);
    for wait in [0, 300, 900, 1_500] {
        rig.select(&["Repaint"]);
        rig.frame();
        let started = Instant::now();
        while rig.client.is_changing_packs() && started.elapsed() < Duration::from_millis(wait) {
            rig.frame();
        }
        rig.client.set_replay_deterministic_mesh(true);
        rig.frame();
        assert!(!rig.client.is_changing_packs());
        assert!(rig.atlas_texels(MAGENTA) >= 256);
        let new = rig.picture();
        rig.client
            .reload_resource_packs(Some(&rig.gpu), Some(&mut rig.phases), &mut |_, _| {})
            .expect("reload");
        let at_once = rig.picture();
        assert_eq!(differing(&new, &at_once), 0);
        rig.client.set_replay_deterministic_mesh(false);
        rig.select(&[]);
        rig.frame();
        rig.finish();
        assert_eq!(rig.atlas_texels(MAGENTA), 0);
    }
}

/// Ending the game while packs are read waits for nothing.
#[test]
fn quitting_does_not_wait_for_the_packs() {
    let Some(mut rig) = Rig::new() else {
        return;
    };
    rig.write_pack("Late", MAGENTA);
    rig.select(&["Late"]);
    rig.frame();
    assert!(rig.client.is_changing_packs());
    let generation = mc_assets::model::installed_generation();
    let Rig {
        client,
        phases,
        gpu,
        ..
    } = rig;
    drop((client, phases, gpu));
    // The thread ends at its next stage and publishes nothing.
    std::thread::sleep(Duration::from_secs(2));
    assert_eq!(mc_assets::model::installed_generation(), generation);
}
