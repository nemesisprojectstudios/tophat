// SPDX-License-Identifier: Apache-2.0

//! Fast flags worth offering, with what they do. The choice of flags, their
//! values and ranges are from Nightcap's src/ui/fflag_presets.cc.

pub enum Offer {
    /// Labels, each with one value for every name.
    Choices(&'static [(&'static str, &'static [&'static str])]),
    Number {
        minimum: i32,
        maximum: i32,
        usual: i32,
    },
}

pub struct Suggestion {
    pub label: &'static str,
    pub hint: &'static str,
    pub names: &'static [&'static str],
    pub offer: Offer,
}

const fn choices(
    label: &'static str,
    hint: &'static str,
    names: &'static [&'static str],
    choices: &'static [(&'static str, &'static [&'static str])],
) -> Suggestion {
    Suggestion {
        label,
        hint,
        names,
        offer: Offer::Choices(choices),
    }
}

const fn number(
    label: &'static str,
    hint: &'static str,
    names: &'static [&'static str],
    (minimum, maximum): (i32, i32),
    usual: i32,
) -> Suggestion {
    Suggestion {
        label,
        hint,
        names,
        offer: Offer::Number {
            minimum,
            maximum,
            usual,
        },
    }
}

const ON: &[(&str, &[&str])] = &[("On", &["True"])];
const ZERO: &[(&str, &[&str])] = &[("On", &["0"])];

pub const GROUPS: &[(&str, &[Suggestion])] = &[
    (
        "Graphics",
        &[
            choices(
                "Smoother edges",
                "Costs a little speed.",
                &["FIntDebugForceMSAASamples"],
                &[("Off", &["0"]), ("2x", &["2"]), ("4x", &["4"])],
            ),
            choices(
                "No grass",
                "Faster.",
                &["FIntFRMMaxGrassDistance", "FIntFRMMinGrassDistance"],
                &[("On", &["0", "0"])],
            ),
            choices(
                "Still grass",
                "Grass does not sway.",
                &["FIntGrassMovementReducedMotionFactor"],
                ZERO,
            ),
            number(
                "Fixed graphics quality",
                "1 is fastest, 21 looks best. The slider in Roblox's menu stops working.",
                &["DFIntDebugFRMQualityLevelOverride"],
                (1, 21),
                10,
            ),
            number(
                "Detail distance",
                "Lower is faster, but objects further away look blocky. Usually 250.",
                &["DFIntCSGLevelOfDetailSwitchingDistance"],
                (0, 10_000),
                250,
            ),
            number(
                "Detail distance, second step",
                "Usually 500.",
                &["DFIntCSGLevelOfDetailSwitchingDistanceL12"],
                (0, 10_000),
                500,
            ),
            number(
                "Detail distance, third step",
                "Usually 2000.",
                &["DFIntCSGLevelOfDetailSwitchingDistanceL23"],
                (0, 10_000),
                2000,
            ),
            number(
                "Detail distance, last step",
                "Usually 3000.",
                &["DFIntCSGLevelOfDetailSwitchingDistanceL34"],
                (0, 10_000),
                3000,
            ),
            choices(
                "Stop updating light",
                "Faster, but light and shadows can be wrong.",
                &["DFFlagDebugPauseVoxelizer"],
                ON,
            ),
            choices(
                "Fewer light updates",
                "Faster, but lights with shadows lag behind.",
                &[
                    "FIntRenderLocalLightUpdatesMax",
                    "FIntRenderLocalLightUpdatesMin",
                ],
                &[("Fewer", &["4", "1"]), ("Fewest", &["1", "1"])],
            ),
            choices(
                "Blurrier floors",
                "Slightly faster. Floors blur further away.",
                &["DFFlagDebugForceAnisoOff"],
                ON,
            ),
            choices(
                "Less texture detail",
                "Uses less video memory.",
                &["FIntDebugTextureManagerSkipMips"],
                &[("Mild", &["1"]), ("Strong", &["2"])],
            ),
            number(
                "Terrain texture detail",
                "Lower uses less video memory. Tophat sets 512.",
                &["FIntTerrainArraySliceSize"],
                (16, 512),
                512,
            ),
            number(
                "Shadow offset",
                "Higher hides striped shadows. Usually 75.",
                &["FIntRenderShadowmapBias"],
                (0, 200),
                75,
            ),
        ],
    ),
    (
        "Performance",
        &[
            choices(
                "Roblox's FPS counter",
                "In the top left corner.",
                &["FFlagDebugDisplayFPS"],
                ON,
            ),
            choices(
                "Rest in the background",
                "Uses less of the processor while you are in another window.",
                &["DFFlagReduceCPUWhenBG"],
                ON,
            ),
            choices(
                "Load things up front",
                "Less pops in later. Takes longer to load and more RAM; best with 16 GB.",
                &[
                    "DFFlagEnableMeshPreloading",
                    "DFFlagEnableTexturePreloading",
                    "DFFlagEnableSoundPreloading",
                ],
                &[("On", &["True", "True", "True"])],
            ),
            choices(
                "Smooth far animations",
                "Costs processor time.",
                &["DFIntAnimationLodThrottleMaxFramesToSkip"],
                ZERO,
            ),
        ],
    ),
    (
        "Menus and sound",
        &[
            choices(
                "No blur behind the menu",
                "",
                &["FIntRobloxGuiBlurIntensity"],
                ZERO,
            ),
            choices(
                "Smaller menus",
                "On high-resolution screens.",
                &["DFFlagDisableDPIScale"],
                ON,
            ),
            number(
                "Voice chat volume",
                "1000 is normal.",
                &["DFIntVoiceChatVolumeThousandths"],
                (0, 3000),
                1000,
            ),
            number(
                "Space around menu text",
                "Usually 1.",
                &["FIntFontSizePadding"],
                (0, 20),
                1,
            ),
            number(
                "Scroll speed in menus",
                "Usually 100.",
                &["FIntScrollWheelDeltaAmount"],
                (10, 500),
                100,
            ),
        ],
    ),
    (
        "Privacy",
        &[choices(
            "Send fewer statistics",
            "Turns off some of Roblox's usage and network reports.",
            &[
                "DFFlagDisableFastLogTelemetry",
                "DFIntHttpInfluxHundredthsPercentage",
                "DFIntClientNetworkInfluxHundredthsPercentage",
                "DFIntRaknetBandwidthInfluxHundredthsPercentageV2",
                "DFIntParallelLuaStatsEventHundredthsPercent",
                "DFIntHttpGAFailureReportPercent",
                "DFIntHttpStatsErrorInfluxReportsPerMillion",
                "DFIntHttpStatsDnsErrorInfluxReportsPerMillion",
                "DFIntHttp2StatsHundredthsPercent",
            ],
            &[("On", &["True", "0", "0", "0", "0", "0", "0", "0", "0"])],
        )],
    ),
];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::flags::{status, Known, Status};

    #[test]
    fn every_suggestion_is_a_valid_flag() {
        let is_valid = |name: &str, value: &str| {
            !matches!(status(name, value, &Known::default()), Status::Invalid(_))
        };
        for suggestion in GROUPS.iter().flat_map(|(_, suggestions)| *suggestions) {
            match &suggestion.offer {
                Offer::Choices(choices) => {
                    for (_, values) in *choices {
                        assert_eq!(values.len(), suggestion.names.len(), "{}", suggestion.label);
                        let mut pairs = suggestion.names.iter().zip(*values);
                        assert!(pairs.all(|(name, value)| is_valid(name, value)));
                    }
                }
                Offer::Number {
                    minimum,
                    maximum,
                    usual,
                } => {
                    assert!((minimum..=maximum).contains(&usual), "{}", suggestion.label);
                    assert!(suggestion.names.iter().all(|name| is_valid(name, "1")));
                }
            }
        }
    }
}
