//! Persistent global application settings and per-film default output orientations.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::adjust::ColorAdjustments;
use crate::error::ScanError;
use crate::formats::InstantFormat;
use crate::rectify::ReframeOptions;

/// Normalize any angle to a cardinal output rotation in `{-90, 0, 90, 180}`.
pub fn normalize_cardinal_deg(deg: i16) -> i16 {
    let steps = (((deg as i32).rem_euclid(360) + 45) / 90) % 4;
    match steps {
        1 => 90,
        2 => 180,
        3 => -90,
        _ => 0,
    }
}

/// Normalize a flatbed orientation flip to `0` or `180` degrees.
pub fn normalize_bed_flip_deg(deg: i16) -> i16 {
    let norm = (deg as i32).rem_euclid(360);
    if (90..270).contains(&norm) {
        180
    } else {
        0
    }
}

fn default_prescan_dpi() -> u32 {
    100
}
fn default_background_mode() -> String {
    "auto".to_string()
}
fn default_fine_dpi() -> u32 {
    300
}
fn default_bit_depth() -> u8 {
    8
}
fn default_export_format() -> String {
    "tiff".to_string()
}
fn default_pass_mode() -> String {
    "smart".to_string()
}
fn default_prefix() -> String {
    "instant".to_string()
}
fn default_curve_preset() -> String {
    "epson_photo".to_string()
}
fn default_adjustments() -> ColorAdjustments {
    ColorAdjustments {
        apply_scanner_icc: true,
        auto_levels: true,
        neutralize_white_border: false,
        black_point: 0.0,
        white_point: 255.0,
        gamma: 1.22,
        curve_points: vec![[0.0, 0.0], [1.0, 1.0]],
        saturation: 0.0,
        lut_path: None,
        lut_strength: 1.0,
    }
}
fn default_true() -> bool {
    true
}
fn default_auto_scan_delay_sec() -> u32 {
    10
}
fn default_gallery_size() -> String {
    "large".to_string()
}

/// Persistent global preferences shared across sessions.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct AppSettings {
    #[serde(default = "default_prescan_dpi")]
    pub prescan_dpi: u32,
    #[serde(default = "default_background_mode")]
    pub background_mode: String,
    #[serde(default = "default_fine_dpi")]
    pub fine_dpi: u32,
    #[serde(default = "default_bit_depth")]
    pub bit_depth: u8,
    #[serde(default = "default_export_format")]
    pub export_format: String,
    pub output_dir: Option<String>,
    #[serde(default = "default_pass_mode")]
    pub pass_mode: String,
    #[serde(default = "default_prefix")]
    pub prefix: String,
    #[serde(default = "default_curve_preset")]
    pub curve_preset: String,
    #[serde(default = "default_adjustments")]
    pub adjustments: ColorAdjustments,
    #[serde(default = "default_true")]
    pub auto_scan_enabled: bool,
    #[serde(default = "default_auto_scan_delay_sec")]
    pub auto_scan_delay_sec: u32,
    #[serde(default = "default_gallery_size")]
    pub gallery_size: String,
    /// Per-film default post-rectification output rotation (`0`, `90`, `-90`, `180`).
    #[serde(default)]
    pub format_default_angles: HashMap<InstantFormat, i16>,
    /// Per-scanner flatbed orientation override (`0` or `180` degrees), keyed by scanner ID.
    #[serde(default)]
    pub scanner_bed_rotations: HashMap<String, i16>,
    /// User-configured eSCL (AirScan) network/IPP-USB scanner base URLs.
    #[serde(default)]
    pub custom_escl_urls: Vec<String>,
    /// Global Crop & Reframe settings (strip scanned borders + synthetic frame + borderless inner).
    #[serde(default)]
    pub reframe: ReframeOptions,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            prescan_dpi: default_prescan_dpi(),
            background_mode: default_background_mode(),
            fine_dpi: default_fine_dpi(),
            bit_depth: default_bit_depth(),
            export_format: default_export_format(),
            output_dir: None,
            pass_mode: default_pass_mode(),
            prefix: default_prefix(),
            curve_preset: default_curve_preset(),
            adjustments: default_adjustments(),
            auto_scan_enabled: default_true(),
            auto_scan_delay_sec: default_auto_scan_delay_sec(),
            gallery_size: default_gallery_size(),
            format_default_angles: HashMap::new(),
            scanner_bed_rotations: HashMap::new(),
            custom_escl_urls: Vec::new(),
            reframe: ReframeOptions::default(),
        }
    }
}

impl AppSettings {
    /// Platform-standard persistent configuration file path.
    pub fn default_settings_path() -> Option<PathBuf> {
        #[cfg(target_os = "macos")]
        {
            return std::env::var_os("HOME").map(|h| {
                PathBuf::from(h)
                    .join("Library")
                    .join("Application Support")
                    .join("instant-scan")
                    .join("settings.json")
            });
        }
        #[cfg(target_os = "windows")]
        {
            return std::env::var_os("APPDATA").map(|a| {
                PathBuf::from(a)
                    .join("instant-scan")
                    .join("settings.json")
            });
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME") {
                return Some(PathBuf::from(xdg).join("instant-scan").join("settings.json"));
            }
            std::env::var_os("HOME").map(|h| {
                PathBuf::from(h)
                    .join(".config")
                    .join("instant-scan")
                    .join("settings.json")
            })
        }
    }

    pub fn default_angle_for(&self, fmt: InstantFormat) -> i16 {
        self.format_default_angles
            .get(&fmt)
            .copied()
            .map(normalize_cardinal_deg)
            .unwrap_or(0)
    }

    pub fn set_default_angle(&mut self, fmt: InstantFormat, deg: i16) {
        let norm = normalize_cardinal_deg(deg);
        if norm == 0 {
            self.format_default_angles.remove(&fmt);
        } else {
            self.format_default_angles.insert(fmt, norm);
        }
    }

    pub fn bed_flip_override_for(&self, scanner_id: &str) -> Option<bool> {
        self.scanner_bed_rotations
            .get(scanner_id)
            .copied()
            .map(|deg| normalize_bed_flip_deg(deg) == 180)
    }

    pub fn set_bed_flip_180(&mut self, scanner_id: &str, flipped: bool) {
        self.scanner_bed_rotations
            .insert(scanner_id.to_string(), if flipped { 180 } else { 0 });
    }

    pub fn normalize_all_angles(&mut self) {
        self.format_default_angles
            .retain(|_, v| {
                let norm = normalize_cardinal_deg(*v);
                *v = norm;
                norm != 0
            });
        for v in self.scanner_bed_rotations.values_mut() {
            *v = normalize_bed_flip_deg(*v);
        }
        let mut seen = std::collections::HashSet::new();
        self.custom_escl_urls.retain(|u| {
            let trimmed = u.trim().to_string();
            !trimmed.is_empty() && seen.insert(trimmed)
        });
    }

    pub fn load_from_path(path: &Path) -> Result<Self, ScanError> {
        let text = std::fs::read_to_string(path)?;
        let mut settings: Self = serde_json::from_str(&text)
            .map_err(|e| ScanError::Protocol(format!("invalid settings JSON: {e}")))?;
        settings.normalize_all_angles();
        Ok(settings)
    }

    pub fn save_to_path(&self, path: &Path) -> Result<(), ScanError> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut copy = self.clone();
        copy.normalize_all_angles();
        let json = serde_json::to_string_pretty(&copy)
            .map_err(|e| ScanError::Protocol(format!("failed to serialize settings: {e}")))?;
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, json)?;
        std::fs::rename(&tmp, path)?;
        Ok(())
    }

    pub fn load_default() -> Self {
        Self::default_settings_path()
            .and_then(|p| Self::load_from_path(&p).ok())
            .unwrap_or_default()
    }

    pub fn save_default(&self) -> Result<PathBuf, ScanError> {
        let path = Self::default_settings_path()
            .ok_or_else(|| ScanError::Protocol("could not determine settings directory".into()))?;
        self.save_to_path(&path)?;
        Ok(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_roundtrip_persists_all_fields_and_format_angles() {
        let path = std::env::temp_dir().join(format!(
            "instant_scan_settings_test_{}.json",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);

        let mut s = AppSettings::default();
        s.fine_dpi = 600;
        s.export_format = "png".into();
        s.pass_mode = "single_pass".into();
        s.prefix = "studio".into();
        s.gallery_size = "spotlight".into();
        s.adjustments.gamma = 1.35;
        s.adjustments.saturation = 12.0;
        s.adjustments.lut_path = Some("C:/LUTs/portra400.cube".into());
        s.adjustments.lut_strength = 0.75;
        s.adjustments.curve_points = vec![[0.0, 0.0], [0.25, 0.30], [0.75, 0.80], [1.0, 1.0]];
        s.set_default_angle(InstantFormat::InstaxWide, 90);
        s.set_default_angle(InstantFormat::Polaroid600, 270);
        s.set_default_angle(InstantFormat::InstaxMini, 0);
        s.set_bed_flip_180("wia:test-scanner", true);
        s.set_bed_flip_180("epson:ES00DD", false);
        s.custom_escl_urls = vec!["http://192.168.1.50/eSCL".into()];
        s.reframe = ReframeOptions {
            enabled: true,
            inner_inset_mm: 0.8,
            border_rgb: [255, 255, 255],
            export_inner: true,
        };

        s.save_to_path(&path).unwrap();
        let loaded = AppSettings::load_from_path(&path).unwrap();
        let _ = std::fs::remove_file(&path);

        assert_eq!(loaded, s);
        assert_eq!(loaded.default_angle_for(InstantFormat::InstaxWide), 90);
        assert_eq!(loaded.default_angle_for(InstantFormat::Polaroid600), -90);
        assert_eq!(loaded.default_angle_for(InstantFormat::InstaxMini), 0);
        assert_eq!(loaded.bed_flip_override_for("wia:test-scanner"), Some(true));
        assert_eq!(loaded.bed_flip_override_for("epson:ES00DD"), Some(false));
        assert_eq!(loaded.bed_flip_override_for("unknown"), None);
        assert_eq!(loaded.custom_escl_urls, vec!["http://192.168.1.50/eSCL"]);
        assert_eq!(loaded.fine_dpi, 600);
        assert_eq!(
            loaded.adjustments.lut_path.as_deref(),
            Some("C:/LUTs/portra400.cube")
        );
        assert!((loaded.adjustments.lut_strength - 0.75).abs() < 1e-6);
        assert_eq!(loaded.adjustments.curve_points.len(), 4);
        assert!(loaded.reframe.enabled);
        assert_eq!(loaded.reframe.border_rgb, [255, 255, 255]);
        assert!(loaded.reframe.export_inner);
    }
}
