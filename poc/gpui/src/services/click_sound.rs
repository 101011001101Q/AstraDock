//! Local click tones matching the original application's three sound profiles.

use std::f64::consts::TAU;

use windows::core::PCWSTR;
use windows::Win32::Media::Audio::{PlaySoundW, SND_MEMORY, SND_NODEFAULT, SND_SYNC};

use crate::config::SoundSettings;

const SAMPLE_RATE: u32 = 48_000;
const ATTACK: f64 = 0.004;
const SILENCE: f64 = 0.0001;

/// Generate and play off the GPUI thread. None means the click is silent.
pub fn play(sound: &SoundSettings, audition: bool) -> Result<(), String> {
    let Some(wav) = waveform(sound, audition) else {
        return Ok(());
    };
    // Synchronous playback keeps the referenced WAV alive through the native call.
    let played = unsafe {
        PlaySoundW(
            PCWSTR(wav.as_ptr()),
            None,
            SND_MEMORY | SND_NODEFAULT | SND_SYNC,
        )
    };
    played
        .as_bool()
        .then_some(())
        .ok_or_else(|| "Windows 无法播放点击音效".into())
}

fn waveform(sound: &SoundSettings, audition: bool) -> Option<Vec<u16>> {
    let volume = if sound.volume.is_finite() {
        sound.volume.clamp(0., 100.)
    } else {
        50.
    };
    if (!audition && !sound.enabled) || volume == 0. {
        return None;
    }
    let (from, to, duration, triangle) = match sound.name.as_str() {
        "soft" => (620.0_f64, 430.0_f64, 0.085_f64, false),
        "deep" => (260., 120., 0.095, true),
        _ => (1150., 650., 0.055, false),
    };
    let count = ((duration + 0.005) * f64::from(SAMPLE_RATE)).round() as u32;
    let data_len = count * 2;
    let mut wav = Vec::with_capacity((count + 22) as usize);
    wav.extend([0x4952, 0x4646]); // RIFF
    write_u32(&mut wav, 36 + data_len);
    wav.extend([0x4157, 0x4556, 0x6d66, 0x2074]); // WAVEfmt
    write_u32(&mut wav, 16);
    wav.extend([1, 1]); // PCM, mono
    write_u32(&mut wav, SAMPLE_RATE);
    write_u32(&mut wav, SAMPLE_RATE * 2);
    wav.extend([2, 16, 0x6164, 0x6174]); // sample alignment, bits, data
    write_u32(&mut wav, data_len);
    let mut phase = 0.0_f64;
    let gain = volume / 100.0 * 0.18;
    for index in 0..count {
        let time = f64::from(index) / f64::from(SAMPLE_RATE);
        let fraction = (time / duration).min(1.);
        let frequency = from * (to / from).powf(fraction);
        phase += frequency / f64::from(SAMPLE_RATE);
        let sine = (phase * TAU).sin();
        let carrier = if triangle {
            sine.asin() * 4. / TAU
        } else {
            sine
        };
        let amplitude = if time < ATTACK {
            SILENCE * (gain / SILENCE).powf(time / ATTACK)
        } else {
            let release = ((time - ATTACK) / (duration - ATTACK)).min(1.);
            gain * (SILENCE / gain).powf(release)
        };
        wav.push((carrier * amplitude * f64::from(i16::MAX)).round() as i16 as u16);
    }
    Some(wav)
}

fn write_u32(wav: &mut Vec<u16>, value: u32) {
    wav.extend([value as u16, (value >> 16) as u16]);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn silent_by_default_and_an_explicit_audition_uses_the_selected_tone() {
        let mut sound = SoundSettings::default();
        assert!(waveform(&sound, false).is_none());
        let bright = waveform(&sound, true).unwrap();
        assert_eq!(&bright[..2], &[0x4952, 0x4646]);
        assert_eq!(bright.len() - 22, 2880);
        sound.enabled = true;
        sound.name = "deep".into();
        let deep = waveform(&sound, false).unwrap();
        assert_eq!(deep.len() - 22, 4800);
        sound.volume = 0.;
        assert!(waveform(&sound, true).is_none());
    }
}
