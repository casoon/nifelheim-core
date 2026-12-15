//! Lossless FLAC for 16 bit PCM (ADR 0017): `flacenc` encodes, `claxon` decodes, both in pure
//! Rust. The content hash is defined over the PCM samples, not over container bytes, so a
//! segment keeps its identity whether it is stored as WAV or FLAC.

use crate::{AudioBuffer, AudioError, PcmHasher, Samples};
use flacenc::{
    bitsink::ByteSink, component::BitRepr, config::Encoder, encode_with_fixed_block_size,
    error::Verify, source::MemSource,
};

/// Magic bytes at the start of every FLAC stream.
pub const FLAC_MAGIC: &[u8; 4] = b"fLaC";

/// Whether `bytes` start like a FLAC stream.
pub fn is_flac(bytes: &[u8]) -> bool {
    bytes.starts_with(FLAC_MAGIC)
}

impl AudioBuffer {
    /// SHA-256 over the format and the samples, independent of the container: the same audio
    /// gives the same hash as WAV, FLAC or in memory. Float samples hash their bit patterns.
    pub fn pcm_sha256(&self) -> String {
        // The hash itself is defined in `pcm_hash`; this is the same over a whole buffer.
        let mut h = PcmHasher::new(
            self.sample_rate,
            self.channels,
            matches!(self.samples, Samples::Float32(_)),
        );
        h.update(self).expect("same sample type");
        h.finish()
    }
}

/// Smallest block `claxon` accepts. A shorter last block would not decode, so the block size is
/// chosen such that the tail of the stream is empty or at least this long.
const MIN_DECODABLE_BLOCK: usize = 16;

fn block_size_for(frames: usize, preferred: usize) -> usize {
    if frames <= preferred {
        return preferred;
    }
    (preferred / 2..=preferred)
        .rev()
        .find(|b| {
            let tail = frames % b;
            tail == 0 || tail >= MIN_DECODABLE_BLOCK
        })
        .unwrap_or(preferred)
}

/// Encodes 16 bit PCM as FLAC. Float samples cannot be stored bit-exactly in FLAC and are
/// refused with [`AudioError::Unsupported`]; the caller keeps those as WAV.
pub fn encode_flac(buffer: &AudioBuffer) -> Result<Vec<u8>, AudioError> {
    buffer.validate()?;
    let Samples::Pcm16(samples) = &buffer.samples else {
        return Err(AudioError::Unsupported);
    };
    if buffer.frames() < MIN_DECODABLE_BLOCK as u64 {
        return Err(AudioError::Invalid("too short for flac"));
    }
    let wide: Vec<i32> = samples.iter().map(|s| i32::from(*s)).collect();
    let config = Encoder::default()
        .into_verified()
        .map_err(|_| AudioError::Invalid("flac config"))?;
    let source = MemSource::from_samples(
        &wide,
        usize::from(buffer.channels),
        16,
        buffer.sample_rate as usize,
    );
    let block_size = block_size_for(buffer.frames() as usize, config.block_size);
    let stream = encode_with_fixed_block_size(&config, source, block_size)
        .map_err(|_| AudioError::Invalid("flac encode"))?;
    let mut sink = ByteSink::new();
    stream
        .write(&mut sink)
        .map_err(|_| AudioError::Invalid("flac write"))?;
    Ok(sink.as_slice().to_vec())
}

/// Decodes a 16 bit FLAC stream.
pub fn decode_flac(bytes: &[u8]) -> Result<AudioBuffer, AudioError> {
    decode_flac_limited(bytes, usize::MAX)
}

/// Bound decoded sample count even when the stream header omits the duration.
pub fn decode_flac_limited(bytes: &[u8], limit: usize) -> Result<AudioBuffer, AudioError> {
    let mut reader =
        claxon::FlacReader::new(bytes).map_err(|_| AudioError::Invalid("flac stream"))?;
    let info = reader.streaminfo();
    if info.bits_per_sample != 16 || !(1..=2).contains(&info.channels) {
        return Err(AudioError::Unsupported);
    }
    let samples = reader
        .samples()
        .take(limit.saturating_add(1))
        .map(|s| {
            s.map_err(|_| AudioError::Invalid("flac data"))
                .and_then(|v| i16::try_from(v).map_err(|_| AudioError::Invalid("flac sample")))
        })
        .collect::<Result<Vec<i16>, _>>()?;
    if samples.len() > limit {
        return Err(AudioError::Invalid("flac length"));
    }
    let buffer = AudioBuffer {
        sample_rate: info.sample_rate,
        channels: info.channels as u16,
        samples: Samples::Pcm16(samples),
    };
    buffer.validate()?;
    Ok(buffer)
}

/// Decodes WAV or FLAC by its first bytes.
pub fn decode_audio(bytes: &[u8]) -> Result<AudioBuffer, AudioError> {
    if is_flac(bytes) {
        decode_flac(bytes)
    } else {
        crate::decode_wav(bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(frames: usize, channels: u16, seed: u32) -> AudioBuffer {
        let mut x = seed;
        let samples = (0..frames * usize::from(channels))
            .map(|i| {
                x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let noise = ((x >> 16) as i16) / 64;
                let wave = ((i as f32 * 0.03).sin() * 12_000.0) as i16;
                wave.saturating_add(noise)
            })
            .collect();
        AudioBuffer {
            sample_rate: 24_000,
            channels,
            samples: Samples::Pcm16(samples),
        }
    }

    #[test]
    fn roundtrip_is_bit_exact_for_mono_stereo_and_odd_lengths() {
        for (frames, channels) in [
            (17, 1),
            (257, 2),
            (4095, 1),
            (4096, 1),
            (4097, 2),
            (50_001, 2),
            (8192 + 3, 1),
        ] {
            let a = tone(frames, channels, frames as u32);
            let flac = encode_flac(&a).unwrap();
            assert!(is_flac(&flac));
            let b = decode_flac(&flac).unwrap_or_else(|e| panic!("{frames}/{channels}: {e}"));
            assert_eq!(a, b, "{frames} frames, {channels} channels");
            assert_eq!(a.pcm_sha256(), b.pcm_sha256());
        }
    }

    #[test]
    fn short_tails_are_avoided_and_tiny_buffers_are_refused() {
        // Callers verify after encoding and keep such a buffer as WAV (ADR 0017).
        assert!(encode_flac(&tone(15, 1, 1)).is_err());
        for frames in [16, 4097 * 2 + 3, 4096 * 3 + 1, 4096 * 5 + 15] {
            let a = tone(frames, 2, 1);
            assert_eq!(
                decode_flac(&encode_flac(&a).unwrap()).unwrap(),
                a,
                "{frames}"
            );
        }
    }

    #[test]
    fn extreme_samples_survive() {
        let a = AudioBuffer {
            sample_rate: 16_000,
            channels: 1,
            samples: Samples::Pcm16([i16::MIN, i16::MAX, 0, -1, 1, i16::MIN, i16::MAX].repeat(700)),
        };
        assert_eq!(decode_flac(&encode_flac(&a).unwrap()).unwrap(), a);
    }

    #[test]
    fn hash_is_independent_of_the_container() {
        let a = tone(3000, 1, 7);
        let via_wav = crate::decode_wav(&crate::encode_wav(&a).unwrap()).unwrap();
        let via_flac = decode_audio(&encode_flac(&a).unwrap()).unwrap();
        assert_eq!(a.pcm_sha256(), via_wav.pcm_sha256());
        assert_eq!(a.pcm_sha256(), via_flac.pcm_sha256());
        let mut other = a.clone();
        if let Samples::Pcm16(v) = &mut other.samples {
            v[10] ^= 1;
        }
        assert_ne!(a.pcm_sha256(), other.pcm_sha256());
    }

    #[test]
    fn float_is_refused_and_garbage_is_an_error() {
        let f = AudioBuffer {
            sample_rate: 24_000,
            channels: 1,
            samples: Samples::Float32(vec![0.1; 100]),
        };
        assert!(matches!(encode_flac(&f), Err(AudioError::Unsupported)));
        assert!(decode_flac(b"fLaC garbage").is_err());
        assert!(decode_flac(b"").is_err());
    }

    #[test]
    fn flac_is_smaller_than_wav_for_tonal_audio() {
        let a = tone(48_000, 1, 3);
        assert!(encode_flac(&a).unwrap().len() < crate::encode_wav(&a).unwrap().len());
    }
}
