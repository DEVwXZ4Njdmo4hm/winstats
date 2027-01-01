//! User configuration: %APPDATA%\winstats\config.toml

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Where the strip goes: "right" (left of the system tray), "left" (left edge of the taskbar)
    pub position: String,
    /// Monitor device interface for the strip. Empty follows the primary taskbar.
    pub monitor: String,
    /// Extra pixels (DIP) to shift the strip away from the edge it is attached to.
    pub offset: i32,
    /// Widgets in display order.
    pub widgets: Vec<String>,
    /// Refresh interval in milliseconds.
    pub update_ms: u32,
    /// Draw a 3-letter vertical label next to chart widgets.
    pub labels: bool,
    /// Colour cpu bars by utilisation (green/yellow/red) instead of a single accent colour.
    pub utilization_colors: bool,
    /// Accent colour: palette name ("system", "blue", "green", ...) or hex like "#2E7CF6".
    pub accent: String,
    /// Box outlines and labels of the widgets, for a light and a dark taskbar: palette name or
    /// "#RRGGBB"; empty = the theme's grey.
    pub outline_light: String,
    pub outline_dark: String,
    /// Per-module colour mode: module (cpu, gpu, mem, disk, net) -> "accent" | "utilization" | "mono" | palette name | hex.
    pub colors: BTreeMap<String, String>,
    /// Force theme: "auto" | "dark" | "light"
    pub theme: String,
    /// Popup background: "more" (thinner than the system material) | "system" | "less" | "solid"
    pub popup_opacity: String,
    /// Text size multiplier for widgets: 0.85 | 1.0 | 1.15 | 1.3
    pub font_scale: f32,
    /// Show P-cores first, then E-cores, instead of the hardware order Windows uses.
    pub group_pe_cores: bool,
    /// Draw a divider between P and E cores in the bar chart and the popup.
    pub split_pe_cores: bool,
    /// Width of line/network/disk chart widgets in DIP: 34 | 48 | 64 | 96
    pub chart_width: u32,
    /// Width of one core bar in the CPU bar chart: "small" | "medium" | "large"
    pub bar_width: String,
    /// Rows in the popup process lists: 5 | 10 | 15 | 20
    pub top_processes: u32,
    /// How often the popup process lists refresh, ms (the charts follow `update_ms`)
    pub proc_update_ms: u32,
    /// Process lists show system processes (services, other accounts) / the user's own
    pub proc_show_system: bool,
    pub proc_show_user: bool,
    /// Popups whose "More" rows are open, e.g. "more:cpu"
    pub popup_more: Vec<String>,
    /// "Where the memory goes" in the memory popup as one bar instead of the pie chart
    pub mem_breakdown_bar: bool,
    /// The battery widget's layout: "horizontal", "compact", "vertical", "vertical_pct"
    pub battery_view: String,
    /// The GPU popup's process list ordered by video memory instead of GPU load
    pub gpu_procs_by_vram: bool,
    /// The NPU widget was put on the strip once (a configuration from before the NPU module gets
    /// it on the first start on a machine with an NPU; removed after that, it stays away)
    pub npu_shown: bool,
    /// This machine's popup rows ("cpu.idle", "gpu.load") whose place is flipped from the
    /// default: shown with the fold closed instead of only under "More", or the other way round.
    pub popup_rows: Vec<String>,
    /// Order of this machine's popup rows the user dragged ("cpu.load", "cpu.uptime", ...); rows
    /// not listed follow the listed row they come after by default
    pub popup_order: Vec<String>,
    /// Vertical taskbar: chart widgets (e.g. "cpu_line") drawn across
    /// the full width of the taskbar, which shows a longer history.
    pub stretched: Vec<String>,
    /// UI language: "en" (English) or "zh" (Simplified Chinese).
    pub language: String,
    /// Network interfaces (by alias, e.g. "Wi-Fi") left out of the widget and the chart.
    pub net_disabled: Vec<String>,
    /// Network speed display: "bytes" (B/s, binary prefixes) | "bits" (bps, decimal prefixes).
    pub net_unit: String,
    /// Put upload above download in the network speed widget.
    pub net_upload_first: bool,
    /// Sample per-process network traffic while the Network card is closed.
    pub net_background: bool,
    /// Temperature display for CPU, GPU and disks. Sensor readings stay in Celsius.
    pub temp_unit: String,
    /// Physical disks (by model) left out of the widget and the chart.
    pub disks_disabled: Vec<String>,
    /// Video adapters (by name) left out of the GPU load; the popup shows the first enabled one.
    pub gpu_disabled: Vec<String>,
    /// Series drawn in the network popup chart (clicking Download / Upload toggles them).
    pub net_chart_rx: bool,
    pub net_chart_tx: bool,
    /// "auto" and "embedded" use a child of the taskbar. "floating" uses a top-level window.
    pub mode: String,
    /// Smooth popup animations (the battery power flow); off also when Windows turns animation
    /// effects off or energy saver is on.
    pub animations: bool,
    /// Look of the strip and the popups: "windows" (like the taskbar) | "vivid" | "mono" | "classic"
    pub style: String,
    /// Hours of history in the battery popup charts: 1 | 6 | 24
    pub battery_history_hours: u32,
    /// Moving flows and glides: "auto" (as Windows' animation effects), "on", "off"
    pub animation_mode: String,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            position: "right".into(),
            monitor: String::new(),
            offset: 0,
            widgets: vec![
                "cpu_bars".into(),
                "cpu_line".into(),
                "mem".into(),
                "gpu".into(),
                "npu".into(),
                "net".into(),
                "disk".into(),
                "battery".into(),
            ],
            update_ms: 1000,
            labels: true,
            utilization_colors: false,
            accent: "blue".into(),
            outline_light: String::new(),
            outline_dark: String::new(),
            colors: BTreeMap::new(),
            theme: "auto".into(),
            popup_opacity: "system".into(),
            font_scale: 1.0,
            group_pe_cores: false,
            split_pe_cores: true,
            chart_width: 34,
            bar_width: "small".into(),
            mode: "auto".into(),
            top_processes: 8,
            proc_update_ms: 2000,
            proc_show_system: true,
            proc_show_user: true,
            popup_more: Vec::new(),
            mem_breakdown_bar: false,
            battery_view: "horizontal".into(),
            gpu_procs_by_vram: false,
            npu_shown: false,
            popup_rows: Vec::new(),
            popup_order: Vec::new(),
            stretched: Vec::new(),
            language: "en".into(),
            net_disabled: Vec::new(),
            net_unit: "bytes".into(),
            net_upload_first: true,
            net_background: false,
            temp_unit: "celsius".into(),
            disks_disabled: Vec::new(),
            gpu_disabled: Vec::new(),
            net_chart_rx: true,
            net_chart_tx: true,
            animations: true,
            style: "windows".into(),
            battery_history_hours: 6,
            animation_mode: "auto".into(),
        }
    }
}

impl Config {
    pub fn path() -> PathBuf {
        crate::util::config_dir().join("config.toml")
    }

    /// Serde ignores unknown settings, including entire tables. Filter the open-ended
    /// colour map before decoding its values, and keep widget and layout indices aligned.
    fn parse(text: &str) -> Result<Self, toml::de::Error> {
        let mut table: toml::Table = toml::from_str(text)?;
        if let Some(colors) = table.get_mut("colors").and_then(toml::Value::as_table_mut) {
            colors.retain(|name, _| crate::widgets::MODULES.iter().any(|&kind| crate::module_key(kind) == name));
        }
        let mut cfg: Self = toml::Value::Table(table).try_into()?;
        cfg.widgets.retain(|name| crate::widgets::is_known(name));
        cfg.stretched.retain(|name| crate::widgets::is_chart(name));
        Ok(cfg)
    }

    /// The first launch saves the defaults after checking local hardware.
    pub fn load() -> Config {
        let path = Self::path();
        match std::fs::read_to_string(&path) {
            Ok(s) => match Self::parse(&s) {
                Ok(c) => c,
                Err(e) => {
                    crate::log!("config parse error: {e}; using defaults");
                    Config::default()
                }
            },
            Err(_) => Config::default(),
        }
    }

    /// Only known settings are written back.
    pub fn save(&self) {
        let path = Self::path();
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        match toml::to_string_pretty(self) {
            Ok(s) => {
                let header = "# winstats configuration\n# widgets: cpu_bars, cpu_line, cpu_mini, gpu, gpu_line, npu, npu_line, mem,\n#          mem_line, mem_text, disk, disk_chart, net, net_chart, battery\n\n";
                if let Err(e) = std::fs::write(&path, format!("{header}{s}")) {
                    crate::log!("config save failed: {e}");
                }
            }
            Err(e) => crate::log!("config serialize failed: {e}"),
        }
    }

    pub fn accent_color(&self) -> crate::canvas::Color {
        crate::widgets::named_color(&self.accent).unwrap_or(crate::widgets::BLUE)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_settings_and_tables_do_not_reset_local_preferences() {
        let old = r#"
            widgets = ["net", "node/cpu_line", "unknown", "disk"]
            stretched = ["node/net_chart", "cpu_line"]
            update_ms = 2500
            share = true
            discovery = true
            ping_host = "unused"
            future_option = [1, 2]
            [colors]
            disk = "orange"
            future_module = { color = "red" }
            [remotes.node]
            enabled = true
            [remotes.node.colors]
            cpu = "green"
            [[future.table]]
            value = true
        "#;
        let cfg = Config::parse(old).unwrap();
        assert_eq!(cfg.widgets, ["net", "disk"]);
        assert_eq!(cfg.stretched, ["cpu_line"]);
        assert_eq!(cfg.update_ms, 2500);
        assert_eq!(cfg.colors.len(), 1);
        assert_eq!(cfg.colors["disk"], "orange");
        let saved = toml::to_string_pretty(&cfg).unwrap();
        assert!(!saved.contains("node") && !saved.contains("share") && !saved.contains("future"));
        assert_eq!(Config::parse(&saved).unwrap().widgets, cfg.widgets);
    }

    #[test]
    fn language_defaults_to_english_and_preserves_explicit_choices() {
        assert_eq!(Config::parse("").unwrap().language, "en");
        for code in ["en", "zh"] {
            let cfg = Config::parse(&format!("language = '{code}'")).unwrap();
            let saved = toml::to_string_pretty(&cfg).unwrap();
            assert_eq!(Config::parse(&saved).unwrap().language, code);
        }
    }

    #[test]
    fn invalid_known_settings_are_still_reported() {
        assert!(Config::parse("update_ms = 'bad'").is_err());
        assert!(Config::parse("[colors]\nnet = 7").is_err());
    }

    #[test]
    fn old_configs_default_to_byte_rates_with_upload_on_top() {
        let cfg = Config::parse("update_ms = 2000\nwidgets = [\"net\", \"disk\"]").unwrap();
        assert_eq!(cfg.net_unit, "bytes");
        assert!(cfg.net_upload_first);
        assert_eq!(cfg.update_ms, 2000);
        assert_eq!(cfg.widgets, vec!["net", "disk"]);
    }

    #[test]
    fn background_network_sampling_is_opt_in_and_survives_config_round_trip() {
        assert!(!Config::parse("").unwrap().net_background);
        for enabled in [true, false] {
            let cfg = Config::parse(&format!("net_background = {enabled}")).unwrap();
            let saved = toml::to_string_pretty(&cfg).unwrap();
            assert_eq!(Config::parse(&saved).unwrap().net_background, enabled);
        }
    }

    #[test]
    fn network_units_survive_config_round_trip() {
        for unit in ["bytes", "bits"] {
            let cfg: Config = toml::from_str(&format!("net_unit = \"{unit}\"")).unwrap();
            let saved = toml::to_string_pretty(&cfg).unwrap();
            let loaded: Config = toml::from_str(&saved).unwrap();
            assert_eq!(loaded.net_unit, unit);
        }
    }

    #[test]
    fn network_speed_order_survives_config_round_trip() {
        for upload_first in [true, false] {
            let cfg = Config::parse(&format!("net_unit = 'bits'\nnet_upload_first = {upload_first}")).unwrap();
            let saved = toml::to_string_pretty(&cfg).unwrap();
            let loaded = Config::parse(&saved).unwrap();
            assert_eq!(loaded.net_upload_first, upload_first);
            assert_eq!(loaded.net_unit, "bits");
        }
    }

    #[test]
    fn old_configs_get_battery_defaults() {
        let cfg: Config = toml::from_str("update_ms = 2000").unwrap();
        assert!(cfg.animations);
        assert_eq!(cfg.battery_history_hours, 6);
    }

    #[test]
    fn old_configs_default_to_celsius() {
        let cfg: Config = toml::from_str("update_ms = 2000\nwidgets = [\"cpu\", \"gpu\"]").unwrap();
        assert_eq!(cfg.temp_unit, "celsius");
        assert_eq!(cfg.update_ms, 2000);
    }

    #[test]
    fn temperature_units_survive_config_round_trip() {
        for unit in ["celsius", "fahrenheit"] {
            let cfg: Config = toml::from_str(&format!("temp_unit = \"{unit}\"")).unwrap();
            let saved = toml::to_string_pretty(&cfg).unwrap();
            let loaded: Config = toml::from_str(&saved).unwrap();
            assert_eq!(loaded.temp_unit, unit);
        }
    }
}
