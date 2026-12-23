// SPDX-License-Identifier: Apache-2.0

//! Every setting the window can change, and the files they live in. Edits stay
//! apart from the files until they are saved, and saving applies them to what is
//! in the file by then, because Roblox writes to its settings file too.

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde_json::{Map, Value};

use crate::roblox_settings::{self, Property};
use crate::{config, paths, yamlcfg};

/// Where a setting is stored.
#[derive(Clone, Copy)]
pub enum Place {
    /// A path in config.yaml.
    Tophat(&'static str),
    /// Properties in Roblox's settings file that always change together.
    Roblox(&'static [Property]),
    /// Roblox flags that are turned off while the setting is on.
    FlagsOff(&'static [&'static str]),
    /// Roblox flags with the values they get while the setting is on.
    Flags(&'static [(&'static str, &'static str)]),
}

#[derive(Clone, Copy)]
pub enum Kind {
    /// The example shown while it is empty, and what is allowed besides that.
    Text(&'static str, fn(&str) -> bool),
    /// The values for on and off.
    Switch(&'static str, &'static str),
    /// Names and values.
    Choice(&'static [(&'static str, &'static str)]),
    Slider {
        maximum: f64,
        step: f64,
        /// What the lowest value means, if not zero.
        lowest: Option<&'static str>,
    },
    Number {
        maximum: f64,
        step: f64,
        /// How zero is stored and what it means.
        zero: Option<(&'static str, &'static str)>,
        unit: &'static str,
    },
}

pub struct Setting {
    pub label: &'static str,
    pub hint: &'static str,
    pub place: Place,
    pub kind: Kind,
    /// What applies while the file does not say.
    pub default: &'static str,
}

/// Switches side by side, with the short names they have there.
pub struct Group {
    pub label: &'static str,
    pub switches: &'static [(&'static str, Setting)],
}

pub struct Section {
    pub title: &'static str,
    pub groups: &'static [Group],
    pub settings: &'static [Setting],
}

const ON_OFF: Kind = Kind::Switch("true", "false");
const LEVEL: Kind = Kind::Slider {
    maximum: 1.0,
    step: 0.05,
    lowest: None,
};
const SENSITIVITY: Kind = Kind::Number {
    maximum: 100.0,
    step: 0.05,
    zero: None,
    unit: "",
};

const fn property(kind: &'static str, name: &'static str) -> Property {
    Property {
        kind,
        name,
        axis: None,
    }
}

const fn axis(name: &'static str, axis: &'static str) -> Property {
    Property {
        kind: "Vector2",
        name,
        axis: Some(axis),
    }
}

const fn setting(
    label: &'static str,
    hint: &'static str,
    place: Place,
    kind: Kind,
    default: &'static str,
) -> Setting {
    Setting {
        label,
        hint,
        place,
        kind,
        default,
    }
}

macro_rules! roblox {
    ($kind:literal, $name:literal) => {
        Place::Roblox(&[property($kind, $name)])
    };
    ($name:literal.$axis:literal) => {
        Place::Roblox(&[axis($name, $axis)])
    };
}

const LIMIT_NOTE: &str = if cfg!(windows) {
    ""
} else {
    "Tophat's cap applies too, and replaces this when it is Unlimited."
};
const HEADSET_NOTE: &str = if cfg!(windows) {
    ""
} else {
    "Tophat does not support headsets."
};

/// On Windows, Roblox's own app draws. Every flag here is on its allowlist.
const SLOW_CARDS: &str = "For slow graphics cards";

const WINDOWS: &[Section] = &[
    Section {
        title: "Graphics",
        groups: &[],
        settings: &[setting(
            "Graphics backend",
            "Direct3D 11 runs on most cards. Vulkan can be faster on newer ones.",
            Place::Tophat("windows.renderer"),
            Kind::Choice(&[
                ("Direct3D 11", "d3d11"),
                ("Vulkan", "vulkan"),
                ("Roblox decides", "auto"),
            ]),
            "d3d11",
        )],
    },
    Section {
        title: "Performance",
        groups: &[],
        settings: &[setting(
            "Roblox goes first",
            "Windows gives Roblox the processor before other programs. Helps when others are busy.",
            Place::Tophat("windows.high_priority"),
            ON_OFF,
            "false",
        )],
    },
    Section {
        title: SLOW_CARDS,
        groups: &[],
        settings: &[
            setting(
                "Lowest render quality",
                "Draws less in the distance and simpler lighting.",
                Place::Flags(&[("DFIntDebugFRMQualityLevelOverride", "1")]),
                ON_OFF,
                "false",
            ),
            setting(
                "Low-quality textures",
                "Saves video memory. Surfaces look blurry.",
                Place::Flags(&[
                    ("DFFlagTextureQualityOverrideEnabled", "True"),
                    ("DFIntTextureQualityOverride", "0"),
                ]),
                ON_OFF,
                "false",
            ),
            setting(
                "No anti-aliasing",
                "Edges look jagged.",
                Place::Flags(&[("FIntDebugForceMSAASamples", "1")]),
                ON_OFF,
                "false",
            ),
            setting(
                "No grass",
                "",
                Place::Flags(&[
                    ("FIntFRMMinGrassDistance", "0"),
                    ("FIntFRMMaxGrassDistance", "0"),
                ]),
                ON_OFF,
                "false",
            ),
            setting(
                "Plain grey sky",
                "",
                Place::Flags(&[("FFlagDebugSkyGray", "True")]),
                ON_OFF,
                "false",
            ),
        ],
    },
    Section {
        title: "Connection",
        groups: &[],
        settings: &[setting(
            "Proxy",
            "An HTTP proxy for downloading Roblox. Roblox itself uses Windows' settings.",
            Place::Tophat("network.proxy"),
            Kind::Text("127.0.0.1:8080", |text| {
                crate::http::parse_proxy(text).is_some()
            }),
            "",
        )],
    },
];

pub const TOPHAT: &[Section] = if cfg!(windows) { WINDOWS } else { LINUX };

const LINUX: &[Section] = &[
    Section {
        title: "Graphics",
        groups: &[],
        settings: &[
            setting(
                "Frame-rate cap",
                "Unlimited gives the lowest input delay but keeps the graphics card busy.",
                Place::Tophat("graphics.frame_rate_limit"),
                Kind::Choice(&[
                    ("Match display", "display"),
                    ("60 fps", "60"),
                    ("120 fps", "120"),
                    ("144 fps", "144"),
                    ("165 fps", "165"),
                    ("240 fps", "240"),
                    ("Unlimited", "unlimited"),
                ]),
                "display",
            ),
            setting(
                "VSync",
                "Automatic never tears and adds the least delay your driver allows.",
                Place::Tophat("graphics.vsync"),
                Kind::Choice(&[("Automatic", "auto"), ("On", "on"), ("Off", "off")]),
                "auto",
            ),
            setting(
                "Graphics backend",
                "OpenGL is for graphics cards without a working Vulkan driver, and usually slower.",
                Place::Tophat("graphics.backend"),
                Kind::Choice(&[("Vulkan", "direct-vulkan"), ("OpenGL", "opengl")]),
                "direct-vulkan",
            ),
            setting(
                "HiDPI",
                "Renders at the display's full resolution when the desktop is scaled.",
                Place::Tophat("window.high_dpi"),
                ON_OFF,
                "false",
            ),
        ],
    },
    Section {
        title: "Performance",
        groups: &[],
        settings: &[
            setting(
                "GameMode",
                "Asks Feral GameMode for full processor speed. Automatic uses it if installed.",
                Place::Tophat("performance.gamemode"),
                Kind::Choice(&[("Automatic", "auto"), ("On", "on"), ("Off", "off")]),
                "auto",
            ),
            setting(
                "Multithreaded rendering",
                "Keeps one worker ready per core. Uses more power, and lowered the frame rate in our test.",
                Place::Tophat("performance.multithreaded_rendering"),
                ON_OFF,
                "false",
            ),
            setting(
                "Memory limit",
                "Closes Roblox if it uses more RAM than this. 0 turns it off.",
                Place::Tophat("performance.memory_limit_mb"),
                Kind::Number {
                    maximum: 1_048_576.0,
                    step: 64.0,
                    zero: Some(("0", "Off")),
                    unit: " MiB",
                },
                "0",
            ),
        ],
    },
    Section {
        title: "Overlay",
        groups: &[
            Group {
                label: "FPS",
                switches: &[
                    (
                        "Now",
                        setting("FPS now", "", Place::Tophat("overlay.fps"), ON_OFF, "false"),
                    ),
                    (
                        "Average",
                        setting(
                            "FPS average",
                            "",
                            Place::Tophat("overlay.fps_average"),
                            ON_OFF,
                            "false",
                        ),
                    ),
                    (
                        "1% low",
                        setting(
                            "FPS 1% low",
                            "",
                            Place::Tophat("overlay.fps_low_1"),
                            ON_OFF,
                            "false",
                        ),
                    ),
                    (
                        "0.1% low",
                        setting(
                            "FPS 0.1% low",
                            "",
                            Place::Tophat("overlay.fps_low_01"),
                            ON_OFF,
                            "false",
                        ),
                    ),
                ],
            },
            Group {
                label: "Frame time",
                switches: &[
                    (
                        "Now",
                        setting(
                            "Frame time now",
                            "",
                            Place::Tophat("overlay.frame_time"),
                            ON_OFF,
                            "false",
                        ),
                    ),
                    (
                        "Average",
                        setting(
                            "Frame time average",
                            "",
                            Place::Tophat("overlay.frame_time_average"),
                            ON_OFF,
                            "false",
                        ),
                    ),
                    (
                        "1% low",
                        setting(
                            "Frame time 1% low",
                            "",
                            Place::Tophat("overlay.frame_time_low_1"),
                            ON_OFF,
                            "false",
                        ),
                    ),
                    (
                        "0.1% low",
                        setting(
                            "Frame time 0.1% low",
                            "",
                            Place::Tophat("overlay.frame_time_low_01"),
                            ON_OFF,
                            "false",
                        ),
                    ),
                ],
            },
            Group {
                label: "Computer",
                switches: &[
                    (
                        "Processor",
                        setting(
                            "Processor use",
                            "",
                            Place::Tophat("overlay.cpu"),
                            ON_OFF,
                            "false",
                        ),
                    ),
                    (
                        "RAM",
                        setting("RAM use", "", Place::Tophat("overlay.ram"), ON_OFF, "false"),
                    ),
                    (
                        "Video memory",
                        setting(
                            "Video memory use",
                            "",
                            Place::Tophat("overlay.vram"),
                            ON_OFF,
                            "false",
                        ),
                    ),
                ],
            },
        ],
        settings: &[
            setting(
                "Frame time graph",
                "One bar per frame. Stutter shows up as yellow bars.",
                Place::Tophat("overlay.graph"),
                ON_OFF,
                "false",
            ),
            setting(
                "Ping",
                "Measured to Roblox's servers in the same data center. Some have none.",
                Place::Tophat("overlay.ping"),
                ON_OFF,
                "false",
            ),
            setting(
                "Server location",
                "Names the server's city for a few seconds after joining.",
                Place::Tophat("overlay.location"),
                ON_OFF,
                "false",
            ),
            setting(
                "Position",
                "",
                Place::Tophat("overlay.position"),
                Kind::Choice(&[
                    ("Bottom left", "bottom-left"),
                    ("Bottom right", "bottom-right"),
                    ("Top left", "top-left"),
                    ("Top right", "top-right"),
                ]),
                "bottom-left",
            ),
            setting(
                "Overlay text size",
                "",
                Place::Tophat("overlay.text_size"),
                Kind::Choice(&[("Small", "18"), ("Medium", "24"), ("Large", "32")]),
                "24",
            ),
        ],
    },
    Section {
        title: "Look",
        groups: &[],
        settings: &[
            setting(
                "Use custom assets",
                "Uses your own cursors, fonts and sounds from Tophat's asset_overlay folder.",
                Place::Tophat("assets.overlay"),
                ON_OFF,
                "true",
            ),
            setting(
                "Replace textures (experimental)",
                "Uses the pictures in Tophat's textures folder. docs/textures.md explains how.",
                Place::Tophat("assets.texture_overrides"),
                ON_OFF,
                "false",
            ),
            setting(
                "Save textures (experimental)",
                "Writes Roblox's textures to textures/saved, to find the ones to replace. Slower.",
                Place::Tophat("assets.save_textures"),
                ON_OFF,
                "false",
            ),
            setting(
                "Roblox theme",
                "",
                Place::Tophat("appearance.theme"),
                Kind::Choice(&[
                    ("From your account", "roblox"),
                    ("Dark", "dark"),
                    ("Light", "light"),
                    ("From the desktop", "system"),
                ]),
                "roblox",
            ),
        ],
    },
    Section {
        title: "Mouse",
        groups: &[],
        settings: &[
            setting(
                "System cursor",
                "Shows your desktop's cursor on top of Roblox's own.",
                Place::Tophat("input.system_cursor"),
                ON_OFF,
                "false",
            ),
            setting(
                "Raw mouse input",
                "Turns the camera by the mouse's own movement, whatever the display's scale.",
                Place::Tophat("input.raw_mouse"),
                ON_OFF,
                "false",
            ),
        ],
    },
    Section {
        title: "Games",
        groups: &[],
        settings: &[
            setting(
                "Close on leave",
                "Closes Roblox when you leave a game, instead of going back to its menu.",
                Place::Tophat("window.close_on_leave"),
                ON_OFF,
                "false",
            ),
            setting(
                "Rejoin after a disconnect",
                "Tries the last game up to 3 times. Not after a kick or for being idle.",
                Place::Tophat("games.auto_rejoin"),
                ON_OFF,
                "false",
            ),
            setting(
                "Remember servers",
                "Lists the last 20 servers on the Play page, to join them again.",
                Place::Tophat("games.history"),
                ON_OFF,
                "true",
            ),
            setting(
                "Proxy",
                "An HTTP proxy for signing in, menus and web pages. Games connect without it.",
                Place::Tophat("network.proxy"),
                Kind::Text("127.0.0.1:8080", |text| {
                    crate::http::parse_proxy(text).is_some()
                }),
                "",
            ),
            setting(
                "Discord status",
                "Shows the game you are playing on your Discord profile.",
                Place::Tophat("integrations.discord_rpc.enabled"),
                ON_OFF,
                "false",
            ),
            setting(
                "Disable screenshots and recording",
                "Best effort: Roblox may ignore this.",
                Place::FlagsOff(&[
                    "DFFlagVideoCaptureServiceEnabled",
                    "FFlagCaptureServiceEnableTakeCaptureApi2",
                ]),
                ON_OFF,
                "false",
            ),
        ],
    },
];

pub const ROBLOX: &[Section] = &[
    Section {
        title: "Graphics",
        groups: &[],
        settings: &[
            setting(
                "Frame-rate limit",
                LIMIT_NOTE,
                roblox!("int", "FramerateCap"),
                Kind::Number {
                    maximum: 9999.0,
                    step: 1.0,
                    zero: Some(("-1", "None")),
                    unit: " fps",
                },
                "-1",
            ),
            setting(
                "Quality level",
                "",
                roblox!("token", "SavedQualityLevel"),
                Kind::Slider {
                    maximum: 10.0,
                    step: 1.0,
                    lowest: Some("Automatic"),
                },
                "0",
            ),
            setting(
                "Start in fullscreen",
                "F11 switches while playing.",
                roblox!("bool", "Fullscreen"),
                ON_OFF,
                "false",
            ),
            setting(
                "Maximum quality",
                "",
                roblox!("bool", "MaxQualityEnabled"),
                ON_OFF,
                "false",
            ),
            setting(
                "Vignette",
                "Darkens the edges of the picture.",
                Place::Roblox(&[
                    property("bool", "VignetteEnabled"),
                    property("bool", "VignetteEnabledCustomOption"),
                ]),
                ON_OFF,
                "false",
            ),
        ],
    },
    Section {
        title: "Sound",
        groups: &[],
        settings: &[
            setting(
                "Master volume",
                "",
                roblox!("float", "MasterVolume"),
                LEVEL,
                "1",
            ),
            setting(
                "Studio master volume",
                "",
                roblox!("float", "MasterVolumeStudio"),
                LEVEL,
                "1",
            ),
            setting(
                "Party voice volume",
                "",
                roblox!("float", "PartyVoiceVolume"),
                LEVEL,
                "1",
            ),
            setting(
                "Voice chat volume",
                "",
                roblox!("float", "VoiceChatVolume"),
                LEVEL,
                "1",
            ),
        ],
    },
    Section {
        title: "Mouse and camera",
        groups: &[],
        settings: &[
            setting(
                "Mouse sensitivity",
                "",
                roblox!("float", "MouseSensitivity"),
                SENSITIVITY,
                "1",
            ),
            setting(
                "First person, sideways",
                "",
                roblox!("MouseSensitivityFirstPerson"."X"),
                SENSITIVITY,
                "1",
            ),
            setting(
                "First person, up and down",
                "",
                roblox!("MouseSensitivityFirstPerson"."Y"),
                SENSITIVITY,
                "1",
            ),
            setting(
                "Third person, sideways",
                "",
                roblox!("MouseSensitivityThirdPerson"."X"),
                SENSITIVITY,
                "1",
            ),
            setting(
                "Third person, up and down",
                "",
                roblox!("MouseSensitivityThirdPerson"."Y"),
                SENSITIVITY,
                "1",
            ),
            setting(
                "Shift lock switch",
                "",
                roblox!("token", "ControlMode"),
                Kind::Switch("1", "0"),
                "0",
            ),
            setting(
                "Invert camera up and down",
                "",
                roblox!("bool", "CameraYInverted"),
                ON_OFF,
                "false",
            ),
        ],
    },
    Section {
        title: "Accessibility",
        groups: &[],
        settings: &[
            setting(
                "Interface transparency",
                "1 is Roblox's normal look. 0 makes its menus solid.",
                roblox!("float", "PreferredTransparency"),
                LEVEL,
                "1",
            ),
            setting(
                "Text size",
                "",
                roblox!("token", "PreferredTextSize"),
                Kind::Choice(&[
                    ("Medium", "1"),
                    ("Large", "2"),
                    ("Larger", "3"),
                    ("Largest", "4"),
                ]),
                "1",
            ),
            setting(
                "Player list layout",
                "",
                roblox!("token", "PeoplePageLayout"),
                Kind::Choice(&[("Cards", "0"), ("List", "1")]),
                "0",
            ),
            setting(
                "Reduce motion",
                "",
                roblox!("bool", "ReducedMotion"),
                ON_OFF,
                "false",
            ),
            setting(
                "Performance stats",
                "Shows Roblox's own bar with memory, processor and network use.",
                roblox!("bool", "PerformanceStatsVisible"),
                ON_OFF,
                "false",
            ),
        ],
    },
    Section {
        title: "Other",
        groups: &[],
        settings: &[
            setting(
                "Chat translation",
                "",
                roblox!("bool", "ChatTranslationEnabled"),
                ON_OFF,
                "false",
            ),
            setting(
                "VR",
                HEADSET_NOTE,
                roblox!("bool", "VREnabled"),
                ON_OFF,
                "false",
            ),
            setting(
                "Controller vibration",
                "",
                roblox!("float", "HapticStrength"),
                LEVEL,
                "1",
            ),
        ],
    },
];

pub fn all() -> impl Iterator<Item = &'static Setting> {
    TOPHAT.iter().chain(ROBLOX).flat_map(|section| {
        let switches = section.groups.iter().flat_map(|group| group.switches);
        switches.map(|(_, setting)| setting).chain(section.settings)
    })
}

pub fn flags_file() -> PathBuf {
    paths::get().config_root.join("fflags.json")
}

pub fn load_flags() -> Result<Map<String, Value>, String> {
    let file = flags_file();
    match std::fs::read_to_string(&file) {
        Ok(text) => {
            serde_json::from_str(&text).map_err(|error| format!("{}: {error}", file.display()))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Map::new()),
        Err(error) => Err(format!("{}: {error}", file.display())),
    }
}

pub fn flag_text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

/// The files as they are, and what the user changed since.
#[derive(Default)]
pub struct Files {
    config: String,
    roblox: String,
    flags: Map<String, Value>,
    /// By label, because the tables above are constants.
    edits: BTreeMap<&'static str, String>,
    /// No value removes the flag.
    flag_edits: BTreeMap<String, Option<String>>,
    /// Changes whenever the flags may have.
    flag_revision: u64,
}

impl Setting {
    /// Its name in a profile. Flags have their own part there.
    fn id(&self) -> Option<String> {
        match self.place {
            Place::Tophat(path) => Some(path.to_string()),
            Place::Roblox(properties) => {
                let first = properties.first()?;
                let axis = first.axis.map_or(String::new(), |axis| format!(".{axis}"));
                Some(format!("roblox.{}{axis}", first.name))
            }
            Place::FlagsOff(_) | Place::Flags(_) => None,
        }
    }

    fn accepts(&self, value: &str) -> bool {
        let in_range = |maximum: f64| {
            let number = value.replace(',', ".").parse::<f64>();
            number.is_ok_and(|number| (0.0..=maximum).contains(&number))
        };
        match self.kind {
            _ if value == self.default => true,
            Kind::Text(_, is_valid) => is_valid(value),
            Kind::Switch(on, off) => value == on || value == off,
            Kind::Choice(options) => options.iter().any(|(_, option)| *option == value),
            Kind::Slider { maximum, .. } => in_range(maximum),
            Kind::Number { maximum, zero, .. } => {
                zero.is_some_and(|(stored, _)| stored == value) || in_range(maximum)
            }
        }
    }
}

/// Edits of flags, to go back to.
#[derive(Clone, Default)]
pub struct FlagEdits(BTreeMap<String, Option<String>>);

impl Files {
    /// Every setting but the flags, by the names profiles use.
    pub fn values(&self) -> BTreeMap<String, String> {
        all()
            .filter_map(|setting| Some((setting.id()?, self.get(setting))))
            .collect()
    }

    /// Takes over what `values` returned once. Returns how many it could not.
    pub fn set_values(&mut self, values: &BTreeMap<String, String>) -> usize {
        let mut used = 0;
        for setting in all() {
            let value = setting.id().and_then(|id| values.get(&id));
            if let Some(value) = value.filter(|value| setting.accepts(value)) {
                self.set(setting, value.clone());
                used += 1;
            }
        }
        values.len() - used
    }

    pub fn add_flags(&mut self, flags: &BTreeMap<String, String>, replaces: bool) {
        if replaces {
            for name in self
                .flags()
                .keys()
                .filter(|name| !flags.contains_key(*name))
            {
                self.set_flag(name, None);
            }
        }
        for (name, value) in flags {
            self.set_flag(name, Some(value.clone()));
        }
    }

    pub fn flag_edits(&self) -> FlagEdits {
        FlagEdits(self.flag_edits.clone())
    }

    pub fn flag_revision(&self) -> u64 {
        self.flag_revision
    }

    pub fn restore_flags(&mut self, edits: FlagEdits) {
        self.flag_revision += 1;
        self.flag_edits = edits.0;
    }

    pub fn roblox_file() -> PathBuf {
        if cfg!(windows) {
            return crate::windows_client::settings_file();
        }
        let environment = &crate::runtime::ProcessEnvironment;
        let paths = crate::runtime::paths::RuntimePaths::from_environment(environment, None);
        roblox_settings::file_in(&paths.android_data_root)
    }

    /// Reads the files again and keeps the edits.
    pub fn reload(&mut self) -> Result<(), String> {
        self.config = config::load_text();
        self.roblox = roblox_settings::load(&Files::roblox_file())?;
        self.flags = load_flags()?;
        self.flag_revision += 1;
        Ok(())
    }

    fn stored(&self, setting: &Setting) -> String {
        let value = match setting.place {
            Place::Tophat(path) => yamlcfg::get(&self.config, path),
            Place::Roblox(properties) => properties
                .iter()
                .find_map(|property| property.get(&self.roblox))
                .map(str::to_string),
            Place::FlagsOff(names) => {
                let is_off = |name: &&str| {
                    self.flags
                        .get(*name)
                        .is_some_and(|value| flag_text(value).eq_ignore_ascii_case("false"))
                };
                Some(names.iter().all(is_off).to_string())
            }
            Place::Flags(flags) => {
                let is_set = |(name, value): &(&str, &str)| {
                    self.flags
                        .get(*name)
                        .is_some_and(|stored| flag_text(stored).eq_ignore_ascii_case(value))
                };
                Some(flags.iter().all(is_set).to_string())
            }
        };
        value
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| setting.default.to_string())
    }

    pub fn get(&self, setting: &Setting) -> String {
        let edit = self.edits.get(setting.label).cloned();
        edit.unwrap_or_else(|| self.stored(setting))
    }

    pub fn set(&mut self, setting: &Setting, value: String) {
        if value == self.stored(setting) {
            self.edits.remove(setting.label);
        } else {
            self.edits.insert(setting.label, value);
        }
    }

    /// Everything that makes Roblox's own app on Windows draw faster.
    pub fn set_fastest(&mut self) {
        let slow_cards = WINDOWS.iter().filter(|section| section.title == SLOW_CARDS);
        for setting in slow_cards.flat_map(|section| section.settings) {
            self.set(setting, "true".to_string());
        }
        let limit = all().find(|setting| setting.label == "Frame-rate limit");
        if let Some(limit) = limit {
            // The most Roblox's own menu offers. It starts at 60.
            self.set(limit, "240".to_string());
        }
    }

    pub fn is_edited(&self, setting: &Setting) -> bool {
        self.edits.contains_key(setting.label)
    }

    pub fn undo(&mut self, setting: &Setting) {
        self.edits.remove(setting.label);
    }

    /// Flags with their values, the edits included.
    pub fn flags(&self) -> BTreeMap<String, String> {
        let mut flags: BTreeMap<_, _> = self
            .flags
            .iter()
            .map(|(name, value)| (name.clone(), flag_text(value)))
            .collect();
        for (name, value) in &self.flag_edits {
            match value {
                Some(value) => flags.insert(name.clone(), value.clone()),
                None => flags.remove(name),
            };
        }
        flags
    }

    pub fn set_flag(&mut self, name: &str, value: Option<String>) {
        self.flag_revision += 1;
        if value == self.flags.get(name).map(flag_text) {
            self.flag_edits.remove(name);
        } else {
            self.flag_edits.insert(name.to_string(), value);
        }
    }

    pub fn edit_count(&self) -> usize {
        self.edits.len() + self.flag_edits.len()
    }

    pub fn discard(&mut self) {
        self.edits.clear();
        self.flag_edits.clear();
        self.flag_revision += 1;
    }

    /// The three files' new contents.
    fn applied(&self) -> (String, String, Map<String, Value>) {
        let (mut config, mut roblox) = (self.config.clone(), self.roblox.clone());
        let mut flags = self.flags.clone();
        for (setting, value) in
            all().filter_map(|setting| Some((setting, self.edits.get(setting.label)?)))
        {
            match setting.place {
                Place::Tophat(path) => config = yamlcfg::set(&config, path, value),
                Place::Roblox(properties) => {
                    for property in properties {
                        roblox = property.set(&roblox, value);
                    }
                }
                Place::Flags(wanted) => {
                    for (name, wanted) in wanted {
                        if value == "true" {
                            flags.insert(name.to_string(), Value::String(wanted.to_string()));
                        } else {
                            flags.remove(*name);
                        }
                    }
                }
                Place::FlagsOff(names) => {
                    for name in names {
                        if value == "true" {
                            flags.insert(name.to_string(), Value::String("False".to_string()));
                        } else {
                            flags.remove(*name);
                        }
                    }
                }
            }
        }
        for (name, value) in &self.flag_edits {
            match value {
                Some(value) => flags.insert(name.clone(), Value::String(value.clone())),
                None => flags.remove(name),
            };
        }
        (config, roblox, flags)
    }

    pub fn save(&mut self) -> Result<(), String> {
        self.reload()?;
        let (config, roblox, flags) = self.applied();
        if config != self.config {
            config::save_text(&config)?;
        }
        if roblox != self.roblox {
            roblox_settings::save(&Files::roblox_file(), &roblox)?;
        }
        if flags != self.flags {
            let text = serde_json::to_string_pretty(&flags).map_err(|error| error.to_string())?;
            let file = flags_file();
            crate::runtime::client_settings::replace_file(&file, &text)
                .map_err(|error| format!("{}: {error}", file.display()))?;
        }
        self.discard();
        self.reload()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(not(windows))]
    fn find(label: &str) -> &'static Setting {
        all().find(|setting| setting.label == label).unwrap()
    }

    #[cfg(not(windows))]
    fn files() -> Files {
        Files {
            config: "graphics:\n  vsync: auto # keep\n  frame_rate_limit: 144\n".to_string(),
            roblox: "<Item class=\"UserGameSettings\"><Properties>\r\n</Properties>".to_string(),
            ..Default::default()
        }
    }

    #[test]
    fn labels_are_unique_and_defaults_are_possible() {
        let mut labels: Vec<_> = all().map(|setting| setting.label).collect();
        let count = labels.len();
        labels.sort();
        labels.dedup();
        assert_eq!(labels.len(), count);
        for setting in all() {
            let is_possible = match setting.kind {
                Kind::Text(_, is_valid) => setting.default.is_empty() || is_valid(setting.default),
                Kind::Switch(on, off) => [on, off].contains(&setting.default),
                Kind::Choice(options) => options.iter().any(|(_, v)| *v == setting.default),
                Kind::Slider { maximum, .. } | Kind::Number { maximum, .. } => {
                    setting.default.parse::<f64>().unwrap() <= maximum
                }
            };
            assert!(is_possible, "{}", setting.label);
        }
    }

    #[test]
    fn windows_switches_only_use_flags_roblox_accepts() {
        let mut files = Files::default();
        let settings = || WINDOWS.iter().flat_map(|section| section.settings);
        for setting in settings() {
            if let Place::Flags(flags) = setting.place {
                assert!(flags
                    .iter()
                    .all(|(name, _)| crate::flags::is_allowlisted(name)));
                assert_eq!(files.stored(setting), "false");
                files.flags = flags
                    .iter()
                    .map(|(name, value)| (name.to_string(), Value::from(*value)))
                    .collect();
                assert_eq!(files.stored(setting), "true");
            }
        }
    }

    // Uses settings that only Linux has.
    #[cfg(not(windows))]
    #[test]
    fn edits_reach_the_right_file_and_only_there() {
        let mut files = files();
        files.set(find("VSync"), "off".to_string());
        files.set(find("Frame-rate cap"), "240".to_string());
        files.set(find("Vignette"), "true".to_string());
        files.set(
            find("Disable screenshots and recording"),
            "true".to_string(),
        );
        files.set_flag("FFlagMine", Some("5".to_string()));
        assert_eq!(files.edit_count(), 5);
        let (config, roblox, flags) = files.applied();
        assert_eq!(
            config,
            "graphics:\n  vsync: off # keep\n  frame_rate_limit: 240\n"
        );
        assert_eq!(roblox.matches(">true</bool>").count(), 2);
        assert_eq!(flags["DFFlagVideoCaptureServiceEnabled"], "False");
        assert_eq!(flags["FFlagMine"], "5");
        assert_eq!(flags.len(), 3);
    }

    // Uses settings that only Linux has.
    #[cfg(not(windows))]
    #[test]
    fn a_profile_brings_every_setting_back() {
        let mut files = files();
        let ids: Vec<_> = all().filter_map(Setting::id).collect();
        let values = files.values();
        assert_eq!(values.len(), ids.len());
        assert_eq!(files.set_values(&values), 0);
        assert_eq!(files.edit_count(), 0);

        let setting = all()
            .find(|one| matches!((one.kind, one.place), (Kind::Switch(..), Place::Tophat(_))))
            .unwrap();
        let Kind::Switch(on, off) = setting.kind else {
            unreachable!()
        };
        let other = if files.get(setting) == on { off } else { on };
        let mut changed = values.clone();
        changed.insert(setting.id().unwrap(), other.to_string());
        changed.insert("not.a.setting".to_string(), "1".to_string());
        assert_eq!(files.set_values(&changed), 1);
        assert_eq!(files.get(setting), other);
        changed.insert(setting.id().unwrap(), "nonsense".to_string());
        assert_eq!(files.set_values(&changed), 2);
        assert_eq!(files.get(setting), other);
    }

    #[test]
    fn imported_flags_join_or_replace_the_others() {
        let one = |name: &str| BTreeMap::from([(name.to_string(), "True".to_string())]);
        let mut files = Files::default();
        files.add_flags(&one("FFlagA"), false);
        files.add_flags(&one("FFlagB"), false);
        assert_eq!(files.flags().len(), 2);
        let before = files.flag_edits();
        files.add_flags(&one("FFlagC"), true);
        assert_eq!(files.flags(), one("FFlagC"));
        files.restore_flags(before);
        assert_eq!(files.flags().len(), 2);
    }

    // Uses settings that only Linux has.
    #[cfg(not(windows))]
    #[test]
    fn going_back_to_the_stored_value_is_no_edit() {
        let mut files = files();
        let vsync = find("VSync");
        files.set(vsync, "on".to_string());
        assert!(files.is_edited(vsync));
        files.set(vsync, "auto".to_string());
        assert_eq!(files.edit_count(), 0);
        files.set_flag("FFlagNew", Some("1".to_string()));
        files.set_flag("FFlagNew", None);
        assert_eq!(files.edit_count(), 0);
        let (config, roblox, _) = files.applied();
        assert_eq!((config, roblox), (files.config, files.roblox));
    }
}
