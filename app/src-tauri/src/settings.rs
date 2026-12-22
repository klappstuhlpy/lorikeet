//! User settings: one JSON file in the app config dir. Anything unreadable means defaults.
use std::io;
use std::path::Path;

use serde::{Deserialize, Serialize};

const SCHEMA: u32 = 1;

/// What to share.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Source {
    Audio,
    Display {
        index: usize,
    },
    Window {
        id: isize,
    },
    File {
        path: String,
    },
    /// A virtual display, attached for as long as it is shared.
    Extend,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Quality {
    Low,
    #[default]
    Balanced,
    High,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Theme {
    #[default]
    System,
    Dark,
    Light,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Accent {
    #[default]
    Cyan,
    Green,
    Violet,
    Coral,
    Amber,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Density {
    #[default]
    Comfortable,
    Compact,
}

/// UI language. A value this version does not know means "follow Windows".
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase", from = "String")]
pub enum Language {
    #[default]
    System,
    En,
    De,
}

impl From<String> for Language {
    fn from(s: String) -> Self {
        match s.as_str() {
            "en" => Language::En,
            "de" => Language::De,
            _ => Language::System,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub schema: u32,
    pub quality: Quality,
    pub fps: u32,
    /// `None`: chosen from quality and frame rate.
    pub bitrate_kbps: Option<u32>,
    pub share_audio: bool,
    pub show_cursor: bool,
    pub volume: u8,
    pub muted: bool,
    pub theme: Theme,
    pub accent: Accent,
    pub density: Density,
    /// Keep `last_source` and `last_device` for the next run.
    pub remember: bool,
    pub last_source: Option<Source>,
    pub last_device: Option<String>,
    pub auto_hide: bool,
    pub autostart: bool,
    pub animations: bool,
    pub language: Language,
    /// Let iPhones and iPads mirror to this PC. Off unless the user turns it on.
    pub receive: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            schema: SCHEMA,
            quality: Quality::default(),
            fps: 30,
            bitrate_kbps: None,
            share_audio: true,
            show_cursor: true,
            volume: 100,
            muted: false,
            theme: Theme::default(),
            accent: Accent::default(),
            density: Density::default(),
            remember: true,
            last_source: None,
            last_device: None,
            auto_hide: true,
            autostart: false,
            animations: true,
            language: Language::default(),
            receive: false,
        }
    }
}

impl Settings {
    /// Brings every value into its valid range.
    pub fn sanitized(mut self) -> Self {
        self.schema = SCHEMA;
        self.fps = if self.fps == 60 { 60 } else { 30 };
        self.bitrate_kbps = self.bitrate_kbps.map(|b| b.clamp(1000, 50_000));
        self.volume = self.volume.min(100);
        // A window handle means nothing, or another window, in the next run. A file is played once.
        self.last_source = self
            .last_source
            .filter(|s| !matches!(s, Source::Window { .. } | Source::File { .. }));
        if !self.remember {
            self.last_source = None;
            self.last_device = None;
        }
        self
    }

    /// Picture size sent to the TV.
    pub fn size(&self) -> (u32, u32) {
        match self.quality {
            Quality::Low => (1280, 720),
            Quality::Balanced | Quality::High => (1920, 1080),
        }
    }

    pub fn effective_kbps(&self) -> u32 {
        self.bitrate_kbps.unwrap_or_else(|| {
            let base = match self.quality {
                Quality::Low => 4000,
                Quality::Balanced => 8000,
                Quality::High => 16_000,
            };
            if self.fps == 60 {
                base * 3 / 2
            } else {
                base
            }
        })
    }

    /// Audio gain in percent after mute and "share audio".
    pub fn gain(&self) -> u8 {
        if self.muted || !self.share_audio {
            0
        } else {
            self.volume
        }
    }

    /// Defaults when the file is missing, damaged or of another schema version.
    pub fn load(path: &Path) -> Self {
        std::fs::read(path)
            .ok()
            .and_then(|b| serde_json::from_slice::<Settings>(&b).ok())
            .filter(|s| s.schema == SCHEMA)
            .unwrap_or_default()
            .sanitized()
    }

    /// Written beside the target and renamed over it, so a crash never leaves half a file.
    pub fn save(&self, path: &Path) -> io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = path.with_extension("tmp");
        std::fs::write(&tmp, serde_json::to_vec_pretty(self)?)?;
        std::fs::rename(&tmp, path)
    }
}
