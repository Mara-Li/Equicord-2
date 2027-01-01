// Phoenix passes indirect results in x8 on arm64. The detours take the output pointer first.
macro_rules! sret_entry {
    ($detour:ident) => {{
        #[cfg(target_arch = "aarch64")]
        #[unsafe(naked)]
        extern "C-unwind" fn entry() {
            core::arch::naked_asm!(
                "mov x6, x5", "mov x5, x4", "mov x4, x3", "mov x3, x2",
                "mov x2, x1", "mov x1, x0", "mov x0, x8", "b {detour}",
                detour = sym $detour,
            );
        }
        #[cfg(target_arch = "x86_64")]
        let entry = $detour;
        entry as *const () as usize
    }};
}

macro_rules! sret_target {
    ($slot:ident) => {{
        #[cfg(target_arch = "aarch64")]
        {
            #[unsafe(naked)]
            extern "C-unwind" fn call() {
                core::arch::naked_asm!(
                    "mov x8, x0", "mov x0, x1", "mov x1, x2", "mov x2, x3",
                    "mov x3, x4", "mov x4, x5", "mov x5, x6",
                    crate::utils::arm64::load_trampoline!("{slot}"),
                    "br x16", slot = sym $slot,
                );
            }
            call as *const () as usize
        }
        #[cfg(target_arch = "x86_64")]
        $slot.load(Ordering::Acquire)
    }};
}

pub(crate) use {sret_entry, sret_target};

pub mod audio_player;
pub mod badges;
pub mod button_menu;
pub mod chat_buttons;
pub(crate) mod collapsible_menu;
pub mod commands;
pub mod composer;
pub(crate) mod content_warning;
pub mod context_menu;
pub mod extensions;
pub mod frecency;
pub mod header_bar;
pub mod images;
pub(crate) mod inbox;
pub(crate) mod incoming_call;
pub mod local_activity;
pub(crate) mod localization;
pub(crate) mod media_tooltips;
pub mod member_list_decorators;
pub(crate) mod message_accessories;
pub(crate) mod message_content_layout;
pub mod message_decorations;
pub mod message_popover;
pub mod messages_loaded;
pub mod nickname_icons;
pub mod notices;
pub mod notifications;
pub(crate) mod overlay;
pub mod profile_sections;
pub mod relative_time;
pub mod self_video;
pub mod self_voice;
pub mod server_list;
pub mod settings;
pub mod settings_sync;
pub mod speaking;
pub mod streamer_mode;
pub(crate) mod surface_classes;
pub mod typing_tweaks;
pub mod user_area;
pub(crate) mod user_avatars;
pub mod user_settings;
