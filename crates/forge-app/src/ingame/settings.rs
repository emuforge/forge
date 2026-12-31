//! **Categorized core and app settings** for [`crate::ingame`].
//!
//! Cores expose one flat list of settings as data; this module groups them into player-friendly
//! categories (`Video`, `Audio`, `System`, `Enhancements`, `Input`) and resolves localized labels,
//! descriptions, and common choice values across all 16 supported locales.

use std::borrow::Cow;

use super::i18n::{Locale, current, t, t_or};

/// Display category for grouping settings in the mini-frontend pause menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SettingCategory {
    /// Picture, aspect ratio, scaling, palettes, filters, and screen layout.
    Video,
    /// Sound volume, audio filters, and sound chips.
    Audio,
    /// Hardware region, model, memory cards, and console behavior.
    System,
    /// Overclocking, sprite limits, HD textures, and speed hacks.
    Enhancements,
    /// Controller ports, rumble, light guns, deadzones, and accessories.
    Input,
}

impl SettingCategory {
    /// All categories in sidebar display order.
    pub const ALL: [Self; 5] =
        [Self::Video, Self::Audio, Self::System, Self::Enhancements, Self::Input];

    /// Localized display label.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Video => t("core_setting.category.video"),
            Self::Audio => t("core_setting.category.audio"),
            Self::System => t("core_setting.category.system"),
            Self::Enhancements => t("core_setting.category.enhancements"),
            Self::Input => t("core_setting.category.input"),
        }
    }

    /// Short localized subtitle.
    #[must_use]
    pub fn subtitle(self) -> &'static str {
        match self {
            Self::Video => t("core_setting.category_sub.video"),
            Self::Audio => t("core_setting.category_sub.audio"),
            Self::System => t("core_setting.category_sub.system"),
            Self::Enhancements => t("core_setting.category_sub.enhancements"),
            Self::Input => t("core_setting.category_sub.input"),
        }
    }
}

/// Maps any core or app setting ID into its [`SettingCategory`].
#[must_use]
pub fn categorize(setting_id: &str) -> SettingCategory {
    match setting_id {
        // App display settings
        "fullscreen" | "aspect" | "integer_scale" | "vsync" | "show_fps" | "smooth_scaling" => {
            SettingCategory::Video
        }
        // App audio settings
        "volume" | "muted" => SettingCategory::Audio,
        // App input settings
        "rumble" => SettingCategory::Input,

        // Core video settings
        "render_scale"
        | "widescreen"
        | "fxaa"
        | "anti_aliasing"
        | "aa"
        | "anisotropy"
        | "tex_filter"
        | "texture_filter"
        | "deinterlace"
        | "dots"
        | "palette"
        | "shades"
        | "mono_palette"
        | "f18a_palette"
        | "overscan"
        | "crop_overscan"
        | "hide_left_bar"
        | "ntsc_filter"
        | "ntsc_blend"
        | "hires_blend"
        | "interlace_mode"
        | "color_correction"
        | "colour_correction"
        | "monochrome_colours"
        | "frame_blending"
        | "lcd_ghosting"
        | "dark_filter"
        | "phosphor"
        | "frame_mix"
        | "gg_extended"
        | "glasses_3d"
        | "one_eye"
        | "tv_type"
        | "av_pack"
        | "pal60"
        | "progressive_scan"
        | "screen_layout"
        | "screen_rotation"
        | "screen_gap"
        | "swap_screens"
        | "rotation"
        | "overlay"
        | "vmu_overlay"
        | "vector_glow"
        | "vector_width"
        | "line_width"
        | "brightness"
        | "bg_layers"
        | "vi_filter"
        | "vi_aa"
        | "texture_compression" => SettingCategory::Video,

        // Core audio settings
        "audio_enhance" | "audio_filter" | "audio_lowpass" | "audio_high_pass" | "audio_hum"
        | "audio_stereo" | "audio_output" | "audio_mode" | "audio_channels" | "audio_dsp"
        | "sound_output" | "fm_chip" | "fm_sound" | "fm_volume" | "psg_volume" | "cdda_volume"
        | "adpcm_volume" | "hrtf" | "md_plus" | "msu1" => SettingCategory::Audio,

        // Core enhancements
        "cpu_overclock" | "cpu_speed" | "no_sprite_limit" | "hd_packs" | "hd_textures"
        | "tex_upscale" | "turbo_rate" | "turbo_i" | "turbo_ii" | "turbo_cross"
        | "turbo_circle" | "button_macros" | "fds_fast_load" | "cd_speed" | "disc_speed"
        | "f18a_enhanced" | "force_60hz" | "hiscores" | "cache_shaders" | "performance"
        | "fast_forward" | "fps_limit" | "async_shaders" => SettingCategory::Enhancements,

        // Core input & accessories
        "controllers"
        | "port_1"
        | "port_2"
        | "port_a"
        | "port_b"
        | "port_a_vmu"
        | "port_b_vmu"
        | "slot_a_card"
        | "slot_b_card"
        | "analog_mode"
        | "multitap"
        | "zapper_crosshair"
        | "phaser_crosshair"
        | "swap_controllers"
        | "keypad_opacity"
        | "dual_stick"
        | "spinners"
        | "spinner_sensitivity"
        | "paddle_sensitivity"
        | "stick_deadzone"
        | "rotate_input"
        | "gbp_rumble"
        | "artificial_rumble"
        | "disable_soft_reset"
        | "solar_sensor"
        | "pak" => SettingCategory::Input,

        // Core hardware / system
        "region" | "system" | "console" | "model" | "machine" | "language" | "favorite_color"
        | "cable" | "broadcast" | "cpu" | "gpu" | "rsp" | "dsp" | "mapper" | "ram_power_state"
        | "disk_side" | "disc-32x" | "ram-cartridge" | "cd_bram" | "tmss" | "cd_model"
        | "cd_card" | "arcade_card" | "psg_revision" | "hucard_bram" | "memcard" | "nvram_save"
        | "free_play" | "difficulty" | "blood_violence" | "left_difficulty"
        | "right_difficulty" | "savekey" | "xm_7800" | "sgm" | "intellivoice" | "rtc"
        | "rtc_mode" | "docked" | "memory_use" => SettingCategory::System,

        other => {
            if other.contains("audio") || other.contains("sound") || other.contains("vol") {
                SettingCategory::Audio
            } else if other.contains("video")
                || other.contains("screen")
                || other.contains("palet")
                || other.contains("lcd")
                || other.contains("ntsc")
                || other.contains("filter")
                || other.contains("scale")
            {
                SettingCategory::Video
            } else if other.contains("overclock")
                || other.contains("turbo")
                || other.contains("sprite")
                || other.contains("hd")
                || other.contains("fast")
            {
                SettingCategory::Enhancements
            } else if other.contains("port")
                || other.contains("pad")
                || other.contains("stick")
                || other.contains("gun")
                || other.contains("rumble")
                || other.contains("key")
            {
                SettingCategory::Input
            } else {
                SettingCategory::System
            }
        }
    }
}

/// Returns the localized player-facing label for a setting ID, falling back to `fallback`.
#[must_use]
pub fn localized_label<'a>(setting_id: &str, fallback: &'a str) -> &'a str {
    if current() == Locale::En {
        return fallback;
    }
    let key = format!("core_setting.label.{setting_id}");
    t_or(&key, fallback)
}

/// Returns the localized short help description for a setting ID (empty string if unknown).
#[must_use]
pub fn localized_description(setting_id: &str) -> &'static str {
    let key = format!("core_setting.desc.{setting_id}");
    t_or(&key, "")
}

/// Returns the localized display string for common choice values (`On`, `Off`, `Auto`, etc.).
#[must_use]
pub fn localized_value(raw: &str) -> Cow<'_, str> {
    let key = match raw {
        "On" => "core_setting.value.on",
        "Off" => "core_setting.value.off",
        "Auto" => "core_setting.value.auto",
        "Automatic" => "core_setting.value.automatic",
        "Default" => "core_setting.value.default",
        "None" => "core_setting.value.none",
        "Console" => "core_setting.value.console",
        "Stretch" => "core_setting.value.stretch",
        "Compact" => "core_setting.value.compact",
        "Detailed" => "core_setting.value.detailed",
        "Normal" => "core_setting.value.normal",
        "Standard" => "core_setting.value.standard",
        "Native" => "core_setting.value.native",
        "Low" => "core_setting.value.low",
        "Medium" => "core_setting.value.medium",
        "High" => "core_setting.value.high",
        "Fast" => "core_setting.value.fast",
        "Accurate" => "core_setting.value.accurate",
        "Authentic" => "core_setting.value.authentic",
        "Always" => "core_setting.value.always",
        "Nearest" => "core_setting.value.nearest",
        "Bilinear" => "core_setting.value.bilinear",
        "Linear" => "core_setting.value.linear",
        "Cubic" => "core_setting.value.cubic",
        "Software" => "core_setting.value.software",
        "Horizontal" => "core_setting.value.horizontal",
        "Vertical" => "core_setting.value.vertical",
        "Side-by-Side" => "core_setting.value.side_by_side",
        "Top only" => "core_setting.value.top_only",
        "Bottom only" => "core_setting.value.bottom_only",
        "Landscape" => "core_setting.value.landscape",
        "Left" => "core_setting.value.left",
        "Right" => "core_setting.value.right",
        "Mono" => "core_setting.value.mono",
        "Stereo" => "core_setting.value.stereo",
        "Color" => "core_setting.value.color",
        "Grayscale" | "Greyscale" => "core_setting.value.grayscale",
        "Random" => "core_setting.value.random",
        "Shared" => "core_setting.value.shared",
        "Per-Game" => "core_setting.value.per_game",
        "Ejected" => "core_setting.value.ejected",
        "Analog" => "core_setting.value.analog",
        "Digital" => "core_setting.value.digital",
        "Force Analog" => "core_setting.value.force_analog",
        "Force Digital" => "core_setting.value.force_digital",
        "Force On" => "core_setting.value.force_on",
        "Unfiltered" => "core_setting.value.unfiltered",
        "Vibrant" => "core_setting.value.vibrant",
        "Blend" => "core_setting.value.blend",
        "Blur" => "core_setting.value.blur",
        "Light" => "core_setting.value.light",
        "Strong" => "core_setting.value.strong",
        "Interpreter" => "core_setting.value.interpreter",
        "Controller" => "core_setting.value.controller",
        "Mouse" => "core_setting.value.mouse",
        "Keyboard" => "core_setting.value.keyboard",
        "Light Gun" | "Light gun" => "core_setting.value.light_gun",
        "Paddle" => "core_setting.value.paddle",
        "Wheel" => "core_setting.value.wheel",
        "Europe" => "core_setting.value.europe",
        "Japan" => "core_setting.value.japan",
        "North America" => "core_setting.value.north_america",
        "Americas" => "core_setting.value.americas",
        "Rest of World" => "core_setting.value.rest_of_world",
        "Square" => "core_setting.value.square",
        "Game" => "core_setting.value.game",
        "English" => "core_setting.value.english",
        "French" => "core_setting.value.french",
        "German" => "core_setting.value.german",
        "Italian" => "core_setting.value.italian",
        "Spanish" => "core_setting.value.spanish",
        "Dutch" => "core_setting.value.dutch",
        "Japanese" => "core_setting.value.japanese",
        "Korean" => "core_setting.value.korean",
        _ => return Cow::Borrowed(raw),
    };
    Cow::Borrowed(t(key))
}
