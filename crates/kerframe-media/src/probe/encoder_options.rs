//! Introspection of profile and level options exposed by linked FFmpeg codecs.

#![expect(
    unsafe_code,
    reason = "reading FFmpeg AVCodec/AVClass option tables requires FFI isolated in kerframe-media"
)]

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::CStr;

use rsmpeg::avcodec::AVCodec;
use rsmpeg::ffi;

const SERVICE_PROFILES: &[&str] = &["auto", "unknown", "none", "unspecific", "default"];
pub(super) const H264_HEVC_LEVELS: &[&str] = &[
    "3.0", "3.1", "4.0", "4.1", "4.2", "5.0", "5.1", "5.2", "6.0", "6.1", "6.2",
];
pub(super) fn x26x_profiles(id: &str) -> &'static [&'static str] {
    match id {
        "libx264" => &["baseline", "main", "high", "high10", "high422"],
        "libx265" => &["main", "main10", "main422-10", "mainstillpicture"],
        _ => &[],
    }
}

const AV1_LEVELS: &[&str] = &[
    "2.0", "2.1", "3.0", "3.1", "4.0", "4.1", "5.0", "5.1", "5.2", "5.3", "6.0", "6.1", "6.2",
    "6.3",
];

struct RawOption {
    name: String,
    unit: String,
    kind: ffi::AVOptionType,
    value: i64,
}

fn base_type(kind: ffi::AVOptionType) -> ffi::AVOptionType {
    kind & !ffi::AV_OPT_TYPE_FLAG_ARRAY
}

fn raw_options(codec: &AVCodec) -> Vec<RawOption> {
    // SAFETY: linked codecs are static and their option tables are immutable.
    let raw = unsafe { &*codec.as_ptr() };
    let class = raw.priv_class;
    if class.is_null() {
        return Vec::new();
    }
    // SAFETY: `class` is a live static AVClass from the codec descriptor.
    let mut option = unsafe { (*class).option };
    let mut options = Vec::new();
    while !option.is_null() {
        // SAFETY: FFmpeg option arrays are terminated by a zeroed entry whose name is null.
        let entry = unsafe { &*option };
        if entry.name.is_null() {
            break;
        }
        // SAFETY: non-null option name is a static NUL-terminated C string.
        let name = unsafe { CStr::from_ptr(entry.name) }
            .to_string_lossy()
            .into_owned();
        let unit = if entry.unit.is_null() {
            String::new()
        } else {
            // SAFETY: non-null unit is a static NUL-terminated C string.
            unsafe { CStr::from_ptr(entry.unit) }
                .to_string_lossy()
                .into_owned()
        };
        // SAFETY: integer options and named constants store their value in this union field.
        let value = unsafe { entry.default_val.i64_ };
        options.push(RawOption {
            name,
            unit,
            kind: entry.type_,
            value,
        });
        // SAFETY: the array is terminated by a null-name sentinel; advancing stays in bounds.
        option = unsafe { option.add(1) };
    }
    options
}

fn profile_name_allowed(name: &str, encoder_id: &str, codec_family: &str) -> bool {
    if name.is_empty() || SERVICE_PROFILES.contains(&name) {
        return false;
    }
    let id = encoder_id.to_ascii_lowercase();
    if id == "prores_ks" {
        return matches!(name, "proxy" | "lt" | "standard" | "hq" | "4444");
    }
    if id == "dnxhd" {
        return matches!(name, "dnxhr_lb" | "dnxhr_sq" | "dnxhr_hq");
    }
    match codec_family {
        "h264" => matches!(
            name,
            "baseline" | "constrained_baseline" | "main" | "high" | "high10"
        ),
        "hevc" => matches!(name, "main" | "main10" | "mainstillpicture"),
        "av1" => name == "main",
        "vp9" => matches!(name, "0" | "2"),
        _ => {
            !name.contains("422")
                && !name.contains("444")
                && !matches!(
                    name,
                    "rext" | "professional" | "mv" | "multiview" | "mainsp" | "scc"
                )
        }
    }
}

fn class_profile_constants(
    options: &[RawOption],
    encoder_id: &str,
    codec_family: &str,
) -> Option<Vec<String>> {
    let profile = options.iter().find(|option| {
        option.name == "profile"
            && base_type(option.kind) == ffi::AV_OPT_TYPE_INT
            && !option.unit.is_empty()
    })?;
    let unit = &profile.unit;
    let mut seen = BTreeSet::new();
    let mut profiles = Vec::new();
    for option in options {
        if base_type(option.kind) != ffi::AV_OPT_TYPE_CONST || &option.unit != unit {
            continue;
        }
        let name = option.name.trim().to_ascii_lowercase();
        if profile_name_allowed(&name, encoder_id, codec_family) && seen.insert(option.value) {
            profiles.push(name);
        }
    }
    Some(profiles)
}

fn normalize_profile_name(raw_name: &str, encoder_id: &str, codec_family: &str) -> Option<String> {
    let lower = raw_name.trim().to_ascii_lowercase();
    let id = encoder_id.to_ascii_lowercase();
    if codec_family == "vp9" {
        let numeric = lower.strip_prefix("profile ").unwrap_or(&lower).trim();
        return Some(numeric.to_owned());
    }
    if id == "prores_ks" || codec_family == "prores" {
        return Some(match lower.as_str() {
            "xq" | "4444xq" => "4444xq".to_owned(),
            _ => lower,
        });
    }
    if id == "dnxhd" || codec_family == "dnxhr" {
        return Some(lower.replace(' ', "_"));
    }
    match codec_family {
        "h264" => match lower.as_str() {
            "baseline" | "constrained baseline" => Some("baseline".to_owned()),
            "main" => Some("main".to_owned()),
            "high" => Some("high".to_owned()),
            "high 10" | "high10" => Some("high10".to_owned()),
            _ => None,
        },
        "hevc" => match lower.as_str() {
            "main" => Some("main".to_owned()),
            "main 10" | "main10" => Some("main10".to_owned()),
            "main still picture" | "mainstillpicture" => Some("mainstillpicture".to_owned()),
            _ => None,
        },
        "av1" => Some(lower),
        _ => Some(lower.replace([' ', '-'], "")),
    }
}

fn codec_profiles(codec: &AVCodec, encoder_id: &str, codec_family: &str) -> Option<Vec<String>> {
    // SAFETY: linked codec descriptors are static and immutable.
    let raw = unsafe { &*codec.as_ptr() };
    if raw.profiles.is_null() {
        return None;
    }
    let mut pointer = raw.profiles;
    let mut seen = BTreeSet::new();
    let mut profiles = Vec::new();
    loop {
        // SAFETY: profile arrays are terminated by AV_PROFILE_UNKNOWN.
        let profile = unsafe { &*pointer };
        if profile.profile == ffi::AV_PROFILE_UNKNOWN || profile.name.is_null() {
            break;
        }
        // SAFETY: non-null profile name is a static NUL-terminated C string.
        let raw_name = unsafe { CStr::from_ptr(profile.name) }.to_string_lossy();
        if let Some(name) = normalize_profile_name(&raw_name, encoder_id, codec_family)
            && profile_name_allowed(&name, encoder_id, codec_family)
            && seen.insert(name.clone())
        {
            profiles.push(name);
        }
        // SAFETY: the AV_PROFILE_UNKNOWN sentinel terminates the array.
        pointer = unsafe { pointer.add(1) };
    }
    (!profiles.is_empty()).then_some(profiles)
}

fn fallback_profiles(encoder_id: &str, codec_family: &str) -> Vec<String> {
    let id = encoder_id.to_ascii_lowercase();
    if id == "prores_ks" || codec_family == "prores" {
        return ["proxy", "lt", "standard", "hq", "4444"]
            .into_iter()
            .map(str::to_owned)
            .collect();
    }
    if id == "dnxhd" || codec_family == "dnxhr" {
        return ["dnxhr_lb", "dnxhr_sq", "dnxhr_hq"]
            .into_iter()
            .map(str::to_owned)
            .collect();
    }
    let names: &[&str] = match codec_family {
        "h264" => &["baseline", "main", "high", "high10"],
        "hevc" => &["main", "main10", "mainstillpicture"],
        "av1" => &["main"],
        "vp9" => &["0", "2"],
        _ => &[],
    };
    names.iter().map(|name| (*name).to_owned()).collect()
}

/// Returns normalized profile option values supported by the codec's FFmpeg metadata.
pub(crate) fn profile_candidates(
    codec: &AVCodec,
    encoder_id: &str,
    codec_family: &str,
) -> Vec<String> {
    let profiles = x26x_profiles(encoder_id);
    if !profiles.is_empty() {
        return profiles.iter().copied().map(str::to_owned).collect();
    }
    let options = raw_options(codec);
    if let Some(profiles) = class_profile_constants(&options, encoder_id, codec_family)
        && !profiles.is_empty()
    {
        return profiles;
    }
    if let Some(profiles) = codec_profiles(codec, encoder_id, codec_family) {
        return profiles;
    }
    fallback_profiles(encoder_id, codec_family)
}

fn class_level_constants(options: &[RawOption]) -> Option<Vec<String>> {
    let level = options.iter().find(|option| {
        option.name == "level"
            && base_type(option.kind) == ffi::AV_OPT_TYPE_INT
            && !option.unit.is_empty()
    })?;
    let unit = &level.unit;
    let mut positions: BTreeMap<i64, usize> = BTreeMap::new();
    let mut levels: Vec<String> = Vec::new();
    for option in options {
        if base_type(option.kind) != ffi::AV_OPT_TYPE_CONST || &option.unit != unit {
            continue;
        }
        let name = option.name.trim().to_ascii_lowercase();
        if name.is_empty() || SERVICE_PROFILES.contains(&name.as_str()) {
            continue;
        }
        if let Some(&position) = positions.get(&option.value) {
            if !levels[position].contains('.') && name.contains('.') {
                levels[position] = name;
            }
        } else {
            positions.insert(option.value, levels.len());
            levels.push(name);
        }
    }
    Some(levels)
}

fn fallback_levels(codec_family: &str) -> Vec<String> {
    let levels: &[&str] = match codec_family {
        "h264" | "hevc" => H264_HEVC_LEVELS,
        "av1" => AV1_LEVELS,
        _ => &[],
    };
    levels.iter().map(|level| (*level).to_owned()).collect()
}

/// Returns normalized level option values supported by the codec family.
pub(crate) fn level_candidates(codec: &AVCodec, codec_family: &str) -> Vec<String> {
    let options = raw_options(codec);
    if let Some(levels) = class_level_constants(&options)
        && !levels.is_empty()
    {
        return levels;
    }
    fallback_levels(codec_family)
}
