//! Audio filters of a player.
//!
//! Every filter is optional; a [`Filters`] value replaces all filters of the
//! player at once, so filters left out are turned off. Which filters a
//! node supports is listed in its `GET /v4/info` answer.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// The filters of a player. `Filters::default()` turns every filter off.
///
/// # Examples
///
/// ```
/// use rda_lavalink::model::filters::{Filters, Timescale};
///
/// // A "nightcore" effect: faster and higher.
/// let filters = Filters::default().timescale(Timescale::new(1.2, 1.2, 1.0));
/// assert!(filters.timescale.is_some());
/// ```
// lavalink: lavalink.dev/api/rest, "Filters": volume, equalizer, karaoke,
// timescale, tremolo, vibrato, rotation, distortion, channelMix, lowPass,
// pluginFilters.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct Filters {
    /// Volume as a factor, from 0.0 to 5.0 (1.0 is unchanged). Values over
    /// 1.0 may clip. Unlike the player volume it applies with the other
    /// filters.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub volume: Option<f32>,
    /// Gains of the 15 equalizer bands.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub equalizer: Option<Vec<EqualizerBand>>,
    /// Removes the vocals of a band (karaoke).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub karaoke: Option<Karaoke>,
    /// Speed, pitch and rate.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timescale: Option<Timescale>,
    /// Volume oscillation.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tremolo: Option<Oscillation>,
    /// Pitch oscillation.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vibrato: Option<Oscillation>,
    /// Rotates the sound around the stereo channels.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rotation: Option<Rotation>,
    /// Distortion.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub distortion: Option<Distortion>,
    /// Mixes the left and right channels.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub channel_mix: Option<ChannelMix>,
    /// Suppresses high frequencies.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub low_pass: Option<LowPass>,
    /// Filters of Lavalink plugins, by plugin name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plugin_filters: Option<Map<String, Value>>,
}

impl Filters {
    /// Sets the filter volume (0.0 to 5.0).
    #[must_use]
    pub fn volume(mut self, volume: f32) -> Self {
        self.volume = Some(volume);
        self
    }

    /// Sets the equalizer bands; bands left out keep a gain of 0.
    #[must_use]
    pub fn equalizer(mut self, bands: impl IntoIterator<Item = EqualizerBand>) -> Self {
        self.equalizer = Some(bands.into_iter().collect());
        self
    }

    /// Sets the timescale filter.
    #[must_use]
    pub fn timescale(mut self, timescale: Timescale) -> Self {
        self.timescale = Some(timescale);
        self
    }

    /// Sets the karaoke filter, which takes the vocals out.
    #[must_use]
    pub fn karaoke(mut self, karaoke: Karaoke) -> Self {
        self.karaoke = Some(karaoke);
        self
    }

    /// Sets the tremolo filter: the volume goes up and down.
    #[must_use]
    pub fn tremolo(mut self, tremolo: Oscillation) -> Self {
        self.tremolo = Some(tremolo);
        self
    }

    /// Sets the vibrato filter: the pitch goes up and down.
    #[must_use]
    pub fn vibrato(mut self, vibrato: Oscillation) -> Self {
        self.vibrato = Some(vibrato);
        self
    }

    /// Sets the rotation filter ("8D audio").
    #[must_use]
    pub fn rotation(mut self, rotation: Rotation) -> Self {
        self.rotation = Some(rotation);
        self
    }

    /// Sets the distortion filter.
    #[must_use]
    pub fn distortion(mut self, distortion: Distortion) -> Self {
        self.distortion = Some(distortion);
        self
    }

    /// Sets the channel mix filter.
    #[must_use]
    pub fn channel_mix(mut self, channel_mix: ChannelMix) -> Self {
        self.channel_mix = Some(channel_mix);
        self
    }

    /// Sets the settings of the filter of a Lavalink plugin, by the name the
    /// plugin gives it. The filters of other plugins stay.
    #[must_use]
    pub fn plugin(mut self, name: impl Into<String>, settings: impl Into<Value>) -> Self {
        self.plugin_filters
            .get_or_insert_default()
            .insert(name.into(), settings.into());
        self
    }

    /// Sets the low-pass filter.
    #[must_use]
    pub fn low_pass(mut self, low_pass: LowPass) -> Self {
        self.low_pass = Some(low_pass);
        self
    }
}

/// The gain of one equalizer band.
// lavalink: lavalink.dev/api/rest, "Equalizer": 15 bands (0 to 14, 25 Hz
// to 16 kHz), gain from -0.25 (muted) to 1.0 (doubled).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct EqualizerBand {
    /// The band, from 0 (25 Hz) to 14 (16 kHz).
    pub band: u8,
    /// The gain, from -0.25 to 1.0; 0 leaves the band unchanged.
    pub gain: f32,
}

impl EqualizerBand {
    /// The highest band number.
    pub const MAX_BAND: u8 = 14;

    /// A band with a gain, both clamped to what Lavalink accepts.
    pub fn new(band: u8, gain: f32) -> Self {
        Self {
            band: band.min(Self::MAX_BAND),
            gain: gain.clamp(-0.25, 1.0),
        }
    }
}

/// The karaoke filter.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct Karaoke {
    /// The effect level, 0.0 to 1.0.
    pub level: f32,
    /// The mono level, 0.0 to 1.0.
    pub mono_level: f32,
    /// The band to filter, in Hz.
    pub filter_band: f32,
    /// The width of the filter.
    pub filter_width: f32,
}

impl Karaoke {
    /// The karaoke filter at `level` and `mono_level`, filtering the band
    /// around `filter_band` Hz with the width `filter_width`.
    pub const fn new(level: f32, mono_level: f32, filter_band: f32, filter_width: f32) -> Self {
        Self {
            level,
            mono_level,
            filter_band,
            filter_width,
        }
    }
}

/// The timescale filter: each value is a factor, 1.0 is unchanged.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct Timescale {
    /// Playback speed (tempo and pitch stay apart).
    pub speed: f32,
    /// Pitch.
    pub pitch: f32,
    /// Rate (speed and pitch together).
    pub rate: f32,
}

impl Timescale {
    /// The timescale with the factors `speed`, `pitch` and `rate`.
    pub const fn new(speed: f32, pitch: f32, rate: f32) -> Self {
        Self { speed, pitch, rate }
    }
}

impl Default for Timescale {
    /// Every factor 1.0: playback unchanged.
    fn default() -> Self {
        Self::new(1.0, 1.0, 1.0)
    }
}

/// The tremolo or vibrato filter.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct Oscillation {
    /// The frequency in Hz (above 0; at most 14 for vibrato).
    pub frequency: f32,
    /// The depth, above 0 and at most 1.
    pub depth: f32,
}

impl Oscillation {
    /// The oscillation at `frequency` Hz with `depth`.
    pub const fn new(frequency: f32, depth: f32) -> Self {
        Self { frequency, depth }
    }
}

/// The rotation filter ("8D audio").
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct Rotation {
    /// Rotations per second.
    pub rotation_hz: f32,
}

impl Rotation {
    /// The rotation at `rotation_hz` rotations per second.
    pub const fn new(rotation_hz: f32) -> Self {
        Self { rotation_hz }
    }
}

/// The distortion filter.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct Distortion {
    /// Sine offset.
    pub sin_offset: f32,
    /// Sine scale.
    pub sin_scale: f32,
    /// Cosine offset.
    pub cos_offset: f32,
    /// Cosine scale.
    pub cos_scale: f32,
    /// Tangent offset.
    pub tan_offset: f32,
    /// Tangent scale.
    pub tan_scale: f32,
    /// Offset.
    pub offset: f32,
    /// Scale.
    pub scale: f32,
}

impl Distortion {
    /// Sets the offset and the scale of the sine part.
    #[must_use]
    pub const fn sin(mut self, offset: f32, scale: f32) -> Self {
        self.sin_offset = offset;
        self.sin_scale = scale;
        self
    }

    /// Sets the offset and the scale of the cosine part.
    #[must_use]
    pub const fn cos(mut self, offset: f32, scale: f32) -> Self {
        self.cos_offset = offset;
        self.cos_scale = scale;
        self
    }

    /// Sets the offset and the scale of the tangent part.
    #[must_use]
    pub const fn tan(mut self, offset: f32, scale: f32) -> Self {
        self.tan_offset = offset;
        self.tan_scale = scale;
        self
    }

    /// Sets the offset and the scale of the whole.
    #[must_use]
    pub const fn overall(mut self, offset: f32, scale: f32) -> Self {
        self.offset = offset;
        self.scale = scale;
        self
    }
}

/// The channel mix filter: how much of each channel goes to each side,
/// each 0.0 to 1.0. All four at 0.5 make the sound mono.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct ChannelMix {
    /// Left to left.
    pub left_to_left: f32,
    /// Left to right.
    pub left_to_right: f32,
    /// Right to left.
    pub right_to_left: f32,
    /// Right to right.
    pub right_to_right: f32,
}

impl ChannelMix {
    /// The mix with the shares `left_to_left`, `left_to_right`,
    /// `right_to_left` and `right_to_right`.
    pub const fn new(
        left_to_left: f32,
        left_to_right: f32,
        right_to_left: f32,
        right_to_right: f32,
    ) -> Self {
        Self {
            left_to_left,
            left_to_right,
            right_to_left,
            right_to_right,
        }
    }
}

impl Default for ChannelMix {
    /// Each channel to its own side only: the sound unchanged.
    fn default() -> Self {
        Self::new(1.0, 0.0, 0.0, 1.0)
    }
}

/// The low-pass filter.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct LowPass {
    /// Smoothing above 1.0; 1.0 or less turns the filter off.
    pub smoothing: f32,
}

impl LowPass {
    /// The low-pass filter with `smoothing`.
    pub const fn new(smoothing: f32) -> Self {
        Self { smoothing }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn every_filter_has_a_setter() {
        let filters = Filters::default()
            .karaoke(Karaoke::new(1.0, 1.0, 220.0, 100.0))
            .tremolo(Oscillation::new(2.0, 0.5))
            .vibrato(Oscillation::new(2.0, 0.5))
            .rotation(Rotation::new(0.25))
            .distortion(Distortion::default().sin(0.5, 1.0).overall(0.0, 2.0))
            .channel_mix(ChannelMix::new(0.5, 0.5, 0.5, 0.5))
            .plugin("echo", json!({"delay": 1.5}))
            .plugin("reverb", true);
        let sent = serde_json::to_value(&filters).unwrap();
        assert_eq!(sent["distortion"]["sinOffset"], 0.5);
        assert_eq!(sent["distortion"]["scale"], 2.0);
        assert_eq!(
            sent["pluginFilters"],
            json!({"echo": {"delay": 1.5}, "reverb": true})
        );
        assert_eq!(sent.as_object().unwrap().len(), 7);
    }

    #[test]
    fn only_set_filters_are_sent() {
        let filters = Filters::default()
            .volume(0.5)
            .equalizer([EqualizerBand::new(20, 2.0)])
            .low_pass(LowPass::new(20.0));
        assert_eq!(
            serde_json::to_value(&filters).unwrap(),
            json!({"volume": 0.5, "equalizer": [{"band": 14, "gain": 1.0}],
                   "lowPass": {"smoothing": 20.0}})
        );
        assert_eq!(serde_json::to_value(Filters::default()).unwrap(), json!({}));
    }

    #[test]
    fn filters_with_unknown_fields_parse() {
        let filters: Filters = serde_json::from_value(json!({
            "timescale": {"speed": 1.0, "pitch": 1.0, "rate": 1.0},
            "pluginFilters": {"echo": {"delay": 1}},
            "fromTheFuture": true
        }))
        .unwrap();
        assert!(filters.timescale.is_some());
        assert!(filters.plugin_filters.unwrap().contains_key("echo"));
    }
}
