use std::ops::ControlFlow;
use std::sync::OnceLock;

use crate::patches::{leyline, locate::functions_referencing};
use crate::utils::arguments;
use crate::utils::flow::{self, Value};
use crate::utils::image::{Callees, Image, Slots};
use crate::utils::ops::{Op, Target};

fn locate(image: &Image) -> Result<[(usize, usize); 2], String> {
    let hover = functions_referencing(image, b"mosaic-item-hover");
    let mut sites = [(0, 0); 2];
    let mut single = 0;
    let builders = [(b"media-open".as_slice(), 1), (b"media-tile-{}-{}", 0)];
    for (i, (label, input)) in builders.into_iter().enumerate() {
        let owners = functions_referencing(image, label);
        let [owner] = hover.intersection(&owners).copied().collect::<Vec<_>>()[..] else {
            return Err(format!("media builder {i} not unique"));
        };
        let (_, end) = image.function_bounds(owner).ok_or("media builder missing")?;
        let mut calls = Vec::new();
        let mut keyed = None;
        flow::walk::<()>(image, owner, end, |ins, state| {
            let target = match ins.op {
                Op::Call(Target::Direct(target)) => Some(target),
                Op::Call(Target::Slot(slot)) => image.slot(slot, Slots::InCode),
                _ => None,
            };
            let Some(target) = target else {
                return ControlFlow::Continue(());
            };
            if let Some((at, key)) = keyed.take()
                && state.argument(input) == Value::Returned(Some(key))
            {
                calls.push((at, key, target));
            }
            if let Value::Address(name) = state.argument(1)
                && state.argument(2) == Value::Constant(label.len() as u64)
                && image.read(name, label.len()) == Some(label)
                && state.argument(3) == Value::Argument(0)
                && state.argument(4) == Value::Argument(1)
            {
                keyed = Some((ins.at, target));
            }
            ControlFlow::Continue(())
        });
        let [(site, key, consumer)] = calls[..] else {
            return Err(format!("media builder {i} has {} key calls", calls.len()));
        };
        if i == 0 {
            leyline::verify_append(image, consumer)?;
            single = owner;
        } else if !image.callees(single, Callees::CALLS).contains(&consumer) {
            return Err("media tiles use different Leyline setters".into());
        }
        arguments::forwards(image, key, 5).map_err(|error| error.describe("media key"))?;
        sites[i] = (site, key);
    }
    Ok(sites)
}

type Key = extern "C-unwind" fn(usize, *const u8, usize, u64, u64) -> usize;
static KEYS: [OnceLock<Key>; 2] = [const { OnceLock::new() }; 2];

extern "C-unwind" fn tag<const I: usize>(item: usize, name: *const u8, len: usize, message: u64, media: u64) -> usize {
    let item = KEYS[I].get().unwrap()(item, name, len, message, media);
    if crate::api::settings_model::get_or("plugins.ImageFilename.enabled", false)
        && let Some(channel) = super::message_decorations::rendered_channel(message)
        && let Some(title) = super::message_accessories::media_tooltip(channel, message, media)
    {
        // SAFETY: the key builder returns the owned Leyline box before its next setter or append.
        return unsafe { super::member_list_decorators::rows::with_tooltip(item, &title) };
    }
    item
}

pub(crate) fn install(image: &Image) -> String {
    let result = locate(image).and_then(|sites| {
        for (i, (site, key)) in sites.into_iter().enumerate() {
            let detour: Key = [tag::<0>, tag::<1>][i];
            crate::utils::hook::replace_direct_call(image, site, key, detour as *const () as usize, || {
                // SAFETY: locate checks both ID arguments and the five-argument key builder.
                let original = unsafe { std::mem::transmute::<usize, Key>(key) };
                KEYS[i].set(original).map_err(|_| "media key already installed")
            })?;
        }
        Ok(())
    });
    match result {
        Ok(()) => "media_tooltips: hooked image tiles".into(),
        Err(error) => format!("media_tooltips: {error}"),
    }
}

#[test]
fn locates_media_tooltips() {
    for variable in ["EQUICORD_TEST_PE", "EQUICORD_TEST_ELF", "EQUICORD_TEST_MACHO"] {
        let Some((_memory, image)) = crate::utils::image::testing::load(variable) else {
            continue;
        };
        let [(open, open_key), (tile, tile_key)] = locate(&image).unwrap_or_else(|error| panic!("{variable}: {error}"));
        let mut pins = crate::utils::pins::Pins::open(&image, "media_tooltips");
        pins.address("open", open);
        pins.address("open_key", open_key);
        pins.address("tile", tile);
        pins.address("tile_key", tile_key);
    }
}
