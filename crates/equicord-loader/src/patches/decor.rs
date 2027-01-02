use std::cell::Cell;
use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::ops::ControlFlow;
use std::sync::{LazyLock, RwLock};

use serde_json::Value;

use super::{better_activities, force_owner_crown};
use crate::api::{SharedString, settings_model};
use crate::components::artwork;
use crate::plugins::natives;
use crate::utils::flow::{self, Value as Source};
use crate::utils::hook::replace_direct_call;
use crate::utils::image::{Callees, Image};

static IMAGES: LazyLock<RwLock<HashMap<u64, String>>> = LazyLock::new(RwLock::default);
static EDITED: LazyLock<RwLock<HashMap<u64, MemberImages>>> = LazyLock::new(RwLock::default);

#[derive(Clone, Default)]
pub(crate) struct MemberImages {
    pub(crate) avatar: Option<String>,
    pub(super) banner: Option<String>,
    decoration: Option<String>,
    pub(crate) prefer_server: bool,
}

pub(crate) fn set_edited_images(args: &Value) -> Result<Value, String> {
    let mut images = HashMap::new();
    if !args[0].is_null() {
        for (id, entry) in args[0].as_object().ok_or("expected a member image map")? {
            let Ok(user) = id.parse() else { continue };
            let url = |key: &str| {
                entry[key]
                    .as_str()
                    .filter(|s| s.starts_with("https://") && s.len() <= 2048)
                    .map(str::to_owned)
            };
            let local = |key: &str| {
                let data = entry[key].as_str()?.strip_prefix("data:image/webp;base64,")?;
                if data.len() > 2 * 1024 * 1024 {
                    return None;
                }
                let bytes = crate::bridge::b64_decode(data);
                if !artwork::static_webp(&bytes, 512) {
                    return None;
                }
                let mut hash = DefaultHasher::new();
                bytes.hash(&mut hash);
                let path = format!("equicord/editusers/{user}-{key}-{}.webp", hash.finish());
                artwork::add(path.clone(), bytes);
                Some(path)
            };
            let avatar = url("avatar").or_else(|| local("avatar"));
            let banner = local("banner");
            let decoration = url("decoration");
            if avatar.is_some() || banner.is_some() || decoration.is_some() {
                let prefer_server = entry["preferServer"] == true;
                images.insert(
                    user,
                    MemberImages {
                        avatar,
                        banner,
                        decoration,
                        prefer_server,
                    },
                );
            }
        }
    }
    let mut edited = EDITED.write().unwrap_or_else(|e| e.into_inner());
    for (id, old) in edited.iter() {
        let next = images.get(id);
        for path in old.avatar.iter().chain(&old.banner) {
            if path.starts_with("equicord/editusers/")
                && !next.is_some_and(|image| image.avatar.as_ref() == Some(path) || image.banner.as_ref() == Some(path))
            {
                artwork::remove(path);
            }
        }
    }
    *edited = images;
    drop(edited);
    crate::plugin_api::member_list_decorators::header::redraw();
    Ok(Value::Bool(true))
}

pub(crate) fn edited_images(user: u64) -> Option<MemberImages> {
    let images = EDITED.read().unwrap_or_else(|e| e.into_inner()).get(&user).cloned()?;
    settings_model::get_or("plugins.EditUsers.enabled", false).then_some(images)
}

fn member_images(guild: u64, user: u64) -> MemberImages {
    if user == 0 {
        return MemberImages::default();
    }
    let mut images = edited_images(user).unwrap_or_default();
    if images.prefer_server && crate::api::state::has_member_avatar(guild, user) {
        images.avatar = None;
    }
    if images.decoration.is_none() && settings_model::get_or("plugins.Decor.enabled", false) {
        images.decoration = IMAGES.read().unwrap_or_else(|e| e.into_inner()).get(&user).cloned();
    }
    images
}

thread_local! {
    static MEMBER: Cell<(u64, u64)> = const { Cell::new((0, 0)) };
}

pub(super) fn enter(guild: u64, user: u64) {
    MEMBER.set((guild, user));
}

fn locate(image: &Image, push: usize) -> Result<Vec<usize>, String> {
    let mut sites = Vec::new();
    for row in force_owner_crown::locate(image)?.rows {
        let calls: Vec<_> = image
            .branches_of(row.at, Callees::CALLS)
            .into_iter()
            .filter_map(|(site, target)| (target == push).then_some(site))
            .collect();
        let mut children = Vec::new();
        let (_, end) = image.function_bounds(row.at).ok_or("missing member row bounds")?;
        flow::walk::<()>(image, row.at, end, |insn, state| {
            if calls.contains(&insn.at) {
                children.push((insn.at, state.argument(0), state.argument(1)));
            }
            ControlFlow::Continue(())
        });
        let pushed = Source::Returned(Some(push));
        let mut candidates = children.windows(3).filter(|group| {
            matches!(group[0].2, Source::Returned(Some(at)) if at != push)
                && group[1].2 == pushed
                && group[2].1 == pushed
                && group[2].2 != pushed
        });
        let Some(group) = candidates.next() else {
            return Err(format!("member avatar missing at {:#x}", row.at - image.base));
        };
        if candidates.next().is_some() {
            return Err("member avatar is ambiguous".into());
        }
        sites.push(group[0].0);
    }
    Ok(sites)
}

extern "C-unwind" fn add_avatar(parent: usize, avatar: usize) -> usize {
    let (guild, user) = MEMBER.take();
    let native = better_activities::native().expect("installed member row builders");
    let images = member_images(guild, user);
    // SAFETY: the row gives this call both owned elements, and the original push consumes them.
    unsafe {
        if images.avatar.is_none() && images.decoration.is_none() {
            return native.push_element(parent, avatar);
        }
        let mut face = native.push_element(native.line(0.0), avatar);
        for (url, size, inset) in [(images.avatar, 32.0, 0.0), (images.decoration, 38.4, -3.2)] {
            let Some(url) = url else { continue };
            let layer = native.styled(native.line(0.0), |style| {
                style.put(style.layout.position, 1u8);
                style.px::<4>(style.layout.inset, inset);
            });
            let layer = native.push_picture(layer, SharedString::owned(&url), size * native.scale(), true);
            face = native.push_element(face, layer);
        }
        native.push_element(parent, face)
    }
}

pub fn install(image: &Image) -> String {
    let Some(native) = better_activities::native() else {
        return "Decor: missing member row builders".into();
    };
    let sites = match locate(image, native.push_element) {
        Ok(sites) => sites,
        Err(err) => return format!("Decor: {err}"),
    };
    natives::register("setMemberDecorations", |args| {
        let mut images = IMAGES.write().unwrap_or_else(|e| e.into_inner());
        if args[0].is_null() {
            images.clear();
        } else {
            for (id, value) in args[0].as_object().ok_or("expected a decoration map")? {
                let Ok(user) = id.parse() else { continue };
                if let Some(url) = value.as_str().filter(|s| s.starts_with("https://") && s.len() <= 512) {
                    images.insert(user, url.to_owned());
                } else {
                    images.remove(&user);
                }
            }
        }
        drop(images);
        crate::plugin_api::member_list_decorators::header::redraw();
        Ok(Value::Bool(true))
    });
    for &site in &sites {
        if let Err(err) = replace_direct_call(
            image,
            site,
            native.push_element,
            add_avatar as *const () as usize,
            || Ok(()),
        ) {
            return format!("Decor: member avatar hook failed: {err}");
        }
    }
    format!("Decor: {} member avatar sites", sites.len())
}

#[cfg(test)]
mod tests {
    use crate::utils::pins::Pins;

    #[test]
    fn edit_users_images_replace_old_overrides_and_leave_decor_intact() {
        use super::{IMAGES, member_images, set_edited_images, settings_model};
        use serde_json::json;

        let _guard = settings_model::tests::LOCK.lock().unwrap_or_else(|e| e.into_inner());
        settings_model::set("plugins.EditUsers.enabled", true);
        settings_model::set("plugins.Decor.enabled", true);
        IMAGES.write().unwrap().insert(40, "https://example.test/decor".into());
        set_edited_images(&json!([{
            "40":{"avatar":"https://example.test/face","decoration":"https://example.test/frame"},
            "41":{"avatar":"file:///ignored"}
        }]))
        .unwrap();
        assert_eq!(
            member_images(0, 40).avatar.as_deref(),
            Some("https://example.test/face")
        );
        assert_eq!(
            member_images(0, 40).decoration.as_deref(),
            Some("https://example.test/frame")
        );
        assert!(member_images(0, 41).avatar.is_none());
        set_edited_images(&json!([{"41":{"avatar":"https://example.test/second"}}])).unwrap();
        assert!(member_images(0, 40).avatar.is_none());
        assert_eq!(
            member_images(0, 40).decoration.as_deref(),
            Some("https://example.test/decor")
        );
        set_edited_images(&json!([null])).unwrap();
        assert!(member_images(0, 41).avatar.is_none());
        IMAGES.write().unwrap().remove(&40);
        settings_model::set("plugins.EditUsers.enabled", false);
        settings_model::set("plugins.Decor.enabled", false);
    }

    #[test]
    fn edit_users_local_images_expire_when_replaced_or_cleared() {
        use super::{member_images, set_edited_images, settings_model};
        use crate::components::artwork;
        use crate::plugin_api::user_avatars;
        use serde_json::json;

        let _guard = settings_model::tests::LOCK.lock().unwrap_or_else(|e| e.into_inner());
        settings_model::set("plugins.EditUsers.enabled", true);
        let webp = |width| {
            let mut output = std::io::Cursor::new(Vec::new());
            image::RgbaImage::new(width, 20)
                .write_to(&mut output, image::ImageFormat::WebP)
                .unwrap();
            format!("data:image/webp;base64,{}", crate::bridge::b64_encode(output.get_ref()))
        };
        let images = json!([{
            "42": {"avatar":webp(256),"banner":webp(512)},
            "43": {"avatar":"data:image/webp;base64,AAAA", "banner": webp(513)}
        }]);
        set_edited_images(&images).unwrap();
        let avatar = member_images(0, 42).avatar.unwrap();
        let banner = crate::patches::banners_everywhere::edit_banner(42).unwrap();
        assert!(user_avatars::source(43, None).is_none());
        assert!(crate::patches::banners_everywhere::edit_banner(43).is_none());
        assert_eq!(user_avatars::asset(&avatar), Some(avatar.as_str()));
        assert_ne!(avatar, banner);
        set_edited_images(&images).unwrap();
        assert!(artwork::has_runtime(&avatar) && artwork::has_runtime(&banner));
        set_edited_images(&json!([{"42":{"avatar":webp(120)}}])).unwrap();
        assert!(!artwork::has_runtime(&avatar) && !artwork::has_runtime(&banner));
        let replacement = user_avatars::source(42, None).unwrap();
        assert!(artwork::has_runtime(&replacement));
        set_edited_images(&json!([null])).unwrap();
        assert!(!artwork::has_runtime(&replacement));
        settings_model::set("plugins.EditUsers.enabled", false);
    }

    #[test]
    fn edit_users_prefers_only_the_current_guilds_avatar() {
        use super::{member_images, set_edited_images, settings_model};
        use crate::api::state;
        use serde_json::json;

        let _guard = settings_model::tests::LOCK.lock().unwrap_or_else(|e| e.into_inner());
        state::reset();
        settings_model::set("plugins.EditUsers.enabled", true);
        set_edited_images(&json!([{
            "42":{"avatar":"https://example.test/face","decoration":"https://example.test/frame","preferServer":true},
            "43":{"avatar":"https://example.test/other"}
        }]))
        .unwrap();
        state::ingest(
            "READY",
            r#"{"guilds":[{"id":"1"},{"id":"2"}],"merged_members":[[{"user_id":"42","avatar":"a"}],[]]}"#,
        );
        use crate::plugin_api::user_avatars::source;
        let server = Some("https://cdn.discordapp.com/guilds/1/users/42/avatars/a.png");
        assert_eq!(source(42, None).as_deref(), Some("https://example.test/face"));
        assert!(source(42, server).is_none());
        assert_eq!(source(43, server).as_deref(), Some("https://example.test/other"));
        assert!(member_images(1, 42).avatar.is_none());
        assert_eq!(
            member_images(1, 42).decoration.as_deref(),
            Some("https://example.test/frame")
        );
        assert_eq!(
            member_images(2, 42).avatar.as_deref(),
            Some("https://example.test/face")
        );
        state::ingest(
            "GUILD_MEMBER_LIST_UPDATE",
            r#"{"guild_id":"2","ops":[{"op":"SYNC","items":[
            {"member":{"user":{"id":"42"},"avatar":"b"}},{"member":{"user":{"id":"43"},"avatar":"c"}}
        ]}]}"#,
        );
        assert!(member_images(2, 42).avatar.is_none());
        assert_eq!(
            member_images(2, 43).avatar.as_deref(),
            Some("https://example.test/other")
        );
        state::ingest(
            "GUILD_MEMBER_UPDATE",
            r#"{"guild_id":"2","user":{"id":"42"},"nick":"New"}"#,
        );
        assert!(member_images(2, 42).avatar.is_none());
        state::ingest(
            "GUILD_MEMBER_UPDATE",
            r#"{"guild_id":"2","user":{"id":"42"},"avatar":null}"#,
        );
        assert_eq!(
            member_images(2, 42).avatar.as_deref(),
            Some("https://example.test/face")
        );
        for (event, data, prefer_server) in [
            (
                "MESSAGE_REACTION_ADD",
                r#"{"guild_id":"2","user_id":"42","member":{"avatar":"a"}}"#,
                true,
            ),
            (
                "THREAD_MEMBERS_UPDATE",
                r#"{"guild_id":"2","added_members":[{"user_id":"42","member":{"avatar":null}}]}"#,
                false,
            ),
            (
                "PASSIVE_UPDATE_V1",
                r#"{"guild_id":"2","members":[{"user_id":"42","avatar":"b"}]}"#,
                true,
            ),
            (
                "PASSIVE_UPDATE_V2",
                r#"{"guild_id":"2","updated_members":[{"user_id":"42","avatar":null}]}"#,
                false,
            ),
            (
                "VOICE_STATE_UPDATE",
                r#"{"guild_id":"2","channel_id":"3","user_id":"42","member":{"avatar":"c"}}"#,
                true,
            ),
            (
                "PASSIVE_UPDATE_V2",
                r#"{"guild_id":"2","updated_voice_states":[{"user_id":"42","channel_id":"3","member":{"avatar":null}}]}"#,
                false,
            ),
        ] {
            state::ingest(event, data);
            assert_eq!(member_images(2, 42).avatar.is_none(), prefer_server, "{event}");
            assert!(member_images(1, 42).avatar.is_none());
        }
        state::ingest("GUILD_MEMBER_REMOVE", r#"{"guild_id":"1","user":{"id":"42"}}"#);
        assert!(member_images(1, 42).avatar.is_some());
        state::ingest(
            "GUILD_MEMBERS_CHUNK",
            r#"{"guild_id":"1","members":[{"user":{"id":"42"},"avatar":"d"}]}"#,
        );
        assert!(member_images(1, 42).avatar.is_none());
        state::ingest("READY", r#"{"guilds":[]}"#);
        assert!(member_images(1, 42).avatar.is_some());
        set_edited_images(&json!([null])).unwrap();
        settings_model::set("plugins.EditUsers.enabled", false);
        state::reset();
    }

    #[test]
    fn locates_decor_avatars() {
        for variable in ["EQUICORD_TEST_PE", "EQUICORD_TEST_ELF", "EQUICORD_TEST_MACHO"] {
            let Some((_memory, image)) = crate::utils::image::testing::load(variable) else {
                continue;
            };
            let native = super::better_activities::locate(&image).unwrap();
            let sites = super::locate(&image, native[0].push_element).unwrap_or_else(|err| panic!("{variable}: {err}"));
            let mut pins = Pins::open(&image, "decor");
            pins.addresses("member_avatar", sites);
        }
    }
}
