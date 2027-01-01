use std::ops::ControlFlow;
use std::sync::OnceLock;

use super::locate::{OUTSIDE_DIRECT_AND_SLOT_CALLS, functions_referencing};
use crate::api::settings_model;
use crate::utils::arguments;
use crate::utils::flow::{self, Value};
use crate::utils::image::Image;
use crate::utils::{hook, ops::Op};

type AddScript = extern "C-unwind" fn(usize, usize, *const u8, usize) -> usize;
static PLAYER: OnceLock<(AddScript, [String; 4])> = OnceLock::new();
#[cfg(any(test, not(all(windows, target_arch = "x86_64"))))]
static WITH_SPOTIFY: [[OnceLock<String>; 101]; 4] = [const { [const { OnceLock::new() }; 101] }; 4];
const FILTER: &str = include_str!("../../../../plugins/betterYoutubeEmbeds/player.js");

fn locate(image: &Image) -> Result<(usize, usize, &str), String> {
    let abi = arguments::abi(image).map_err(|err| err.describe("media player"))?;
    let output = flow::output_register(abi);
    let first = usize::from(!image.arm64);
    let mut matches = Vec::new();
    for start in functions_referencing(image, b"(function () {") {
        let Some((_, end)) = image.function_bounds(start) else {
            continue;
        };
        let calls = image.branches(start, end, OUTSIDE_DIRECT_AND_SLOT_CALLS);
        flow::walk::<()>(image, start, end, |ins, state| {
            if matches!(ins.op, Op::Call(_))
                && let (Value::Stack(out), Value::Stack(builder), Value::Address(addr), Value::Constant(len)) = (
                    state.value(output),
                    state.argument(first),
                    state.argument(first + 1),
                    state.argument(first + 2),
                )
                && out != builder
                && len <= 65536
                && let Some(script) = image.read(addr, len as usize).and_then(|s| str::from_utf8(s).ok())
                && script.contains("youtube-nocookie")
                && script.contains("discordEmbedDiag")
                && script.trim_end().ends_with("})();")
                && let Some(&(_, target)) = calls.iter().find(|(at, _)| *at == ins.at)
            {
                matches.push((ins.at, target, script));
            }
            ControlFlow::Continue(())
        });
    }
    let [(site, target, script)] = matches[..] else {
        return Err(format!("found {} media player script calls", matches.len()));
    };
    if image.arm64 {
        let (_, end) = image.function_bounds(target).ok_or("media player builder missing")?;
        let mut data = None;
        let mut slice = false;
        let mut copied = false;
        flow::walk_with_output::<()>(image, target, end, |ins, state| {
            match ins.op {
                Op::Store {
                    pair: Some(reg),
                    size: 8,
                    mem,
                    ..
                } if state.value(reg) == Value::Argument(1) => {
                    data = Some((mem.base, mem.offset + 16));
                }
                Op::Store { src, size: 8, mem, .. } if state.operand(src) == Value::Argument(2) => {
                    slice |= data == Some((mem.base, mem.offset));
                }
                Op::Jump(_) | Op::Call(_) if slice => {
                    copied |= state.argument(0) == Value::Output
                        && state.argument(1) == Value::Argument(0)
                        && matches!(state.argument(2), Value::Constant(24..=4096));
                }
                _ => {}
            }
            ControlFlow::Continue(())
        });
        if !copied {
            return Err(format!("media player builder changed: script={slice:?}"));
        }
    } else {
        arguments::forwards(image, target, 4).map_err(|err| err.describe("media player script"))?;
    }
    Ok((site, target, script))
}

#[cfg(target_arch = "aarch64")]
#[unsafe(naked)]
extern "C-unwind" fn script_entry() {
    core::arch::naked_asm!(
        "mov x3, x2", "mov x2, x1", "mov x1, x0", "mov x0, x8",
        "b {detour}", detour = sym add_script,
    );
}

pub(super) fn spotify_script(volume_percent: f64) -> String {
    let player = include_str!("../../../../plugins/fixSpotifyEmbeds/player.js");
    let volume = volume_percent.clamp(0.0, 100.0) / 100.0;
    format!(";{player}({volume:.4});")
}

extern "C-unwind" fn add_script(out: usize, builder: usize, data: *const u8, len: usize) -> usize {
    let (original, scripts) = PLAYER.get().expect("installed media player");
    let index = if settings_model::get_or("plugins.BetterYouTubeEmbeds.enabled", false) {
        let ads = settings_model::get_or("plugins.BetterYouTubeEmbeds.blockAds", true);
        let recovery = settings_model::get_or("plugins.BetterYouTubeEmbeds.fixBlockedEmbeds", true);
        match (ads, recovery) {
            (true, true) => 0,
            (true, false) => 1,
            (false, true) => 2,
            (false, false) => 3,
        }
    } else {
        3
    };
    let script = &scripts[index];
    #[cfg(any(test, not(all(windows, target_arch = "x86_64"))))]
    if settings_model::get_or("plugins.FixSpotifyEmbeds.enabled", false) {
        let volume = settings_model::value("plugins.FixSpotifyEmbeds.volume")
            .and_then(|v| v.as_f64())
            .unwrap_or(10.0)
            .clamp(0.0, 100.0)
            .round() as usize;
        let combined =
            WITH_SPOTIFY[index][volume].get_or_init(|| format!("{script}\n{}", spotify_script(volume as f64)));
        return original(out, builder, combined.as_ptr(), combined.len());
    }
    if index == 3 {
        return original(out, builder, data, len);
    }
    original(out, builder, script.as_ptr(), script.len())
}

pub fn install(image: &Image) -> String {
    let (site, target, script) = match locate(image) {
        Ok(found) => found,
        Err(err) => return format!("BetterYouTubeEmbeds: {err}"),
    };
    let scripts = [(true, true), (true, false), (false, true), (false, false)].map(|(ads, recovery)| {
        if ads || recovery {
            format!("{script}\n;{FILTER}({ads},{recovery});")
        } else {
            script.to_owned()
        }
    });
    #[cfg(target_arch = "aarch64")]
    let entry = script_entry as *const () as usize;
    #[cfg(target_arch = "x86_64")]
    let entry = add_script as *const () as usize;
    match hook::replace_direct_call(image, site, target, entry, || {
        #[cfg(target_arch = "x86_64")]
        // SAFETY: the verified call moves the builder into the output and borrows a static script slice.
        let original = unsafe { std::mem::transmute::<usize, AddScript>(target) };
        #[cfg(target_arch = "aarch64")]
        let original = {
            static TARGET: OnceLock<usize> = OnceLock::new();
            extern "C-unwind" fn forward(out: usize, builder: usize, data: *const u8, len: usize) -> usize {
                let target = *TARGET.get().expect("installed media player");
                // SAFETY: locate checks the output in x8 and the builder and script slice in x0 through x2.
                unsafe {
                    crate::utils::arm64::call_sret(
                        target,
                        out as *mut u8,
                        [builder, data as usize, len, 0, 0, 0, 0, 0],
                    );
                }
                out
            }
            TARGET.set(target).map_err(|_| "player script already installed")?;
            forward as AddScript
        };
        PLAYER
            .set((original, scripts))
            .map_err(|_| "player script already installed")
    }) {
        Ok(()) => format!("BetterYouTubeEmbeds: player script at {:#x}", site - image.base),
        Err(err) => format!("BetterYouTubeEmbeds: {err}"),
    }
}

#[test]
fn player_script_forwards_the_builder_and_respects_independent_switches() {
    extern "C-unwind" fn capture(out: usize, builder: usize, data: *const u8, len: usize) -> usize {
        assert_eq!((out, builder), (5, 9));
        for script in &PLAYER.get().unwrap().1 {
            if data == script.as_ptr() {
                assert_eq!(len, script.len());
                return len;
            }
        }
        for (index, variants) in WITH_SPOTIFY.iter().enumerate() {
            if let Some(script) = variants[37].get().filter(|s| data == s.as_ptr()) {
                assert_eq!(len, script.len());
                assert!(script.starts_with(&PLAYER.get().unwrap().1[index]));
                assert!(script.contains("open.spotify.com/embed/"));
                assert!(script.ends_with("(0.3700);"));
                return 10 + index;
            }
        }
        assert_eq!((data, len), (std::ptr::null(), 0));
        0
    }

    let _lock = settings_model::tests::LOCK
        .lock()
        .unwrap_or_else(|err| err.into_inner());
    PLAYER
        .set((capture, ["abc".into(), "ab".into(), "a".into(), "host".into()]))
        .unwrap();
    let keys = [
        "plugins.BetterYouTubeEmbeds.enabled",
        "plugins.BetterYouTubeEmbeds.blockAds",
        "plugins.BetterYouTubeEmbeds.fixBlockedEmbeds",
    ];
    let saved = keys.map(settings_model::value);
    let enabled = "plugins.FixSpotifyEmbeds.enabled";
    let volume = "plugins.FixSpotifyEmbeds.volume";
    let old_enabled = settings_model::value(enabled);
    let old_volume = settings_model::value(volume);
    settings_model::write_quiet(enabled, Some(false.into()));
    for (flags, expected) in [
        ([false, true, true], 0),
        ([true, false, false], 0),
        ([true, false, true], 1),
        ([true, true, false], 2),
        ([true, true, true], 3),
    ] {
        for (key, flag) in keys.into_iter().zip(flags) {
            settings_model::set(key, flag);
        }
        assert_eq!(add_script(5, 9, std::ptr::null(), 0), expected);
    }
    settings_model::write_quiet(enabled, Some(true.into()));
    settings_model::write_quiet(volume, Some(37.into()));
    assert_eq!(add_script(5, 9, std::ptr::null(), 0), 10);
    settings_model::write_quiet(keys[0], Some(false.into()));
    assert_eq!(add_script(5, 9, std::ptr::null(), 0), 13);
    settings_model::write_quiet(enabled, old_enabled);
    settings_model::write_quiet(volume, old_volume);
    for (key, value) in keys.into_iter().zip(saved) {
        settings_model::write_quiet(key, value);
    }
}

#[test]
fn locates_media_player_script() {
    for variable in ["EQUICORD_TEST_PE", "EQUICORD_TEST_ELF", "EQUICORD_TEST_MACHO"] {
        let Some((_memory, image)) = crate::utils::image::testing::load(variable) else {
            continue;
        };
        let (site, target, _) = locate(&image).unwrap_or_else(|err| panic!("{variable}: {err}"));
        let mut pins = crate::utils::pins::Pins::open(&image, "better_youtube_embeds");
        pins.address("player", site);
        pins.address("add_script", target);
    }
}
