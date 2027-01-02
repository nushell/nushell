use nu_engine::command_prelude::*;
use nu_protocol::Signals;
use rand::{RngExt, distr::Alphanumeric, rng};

#[derive(Clone, Copy)]
pub(super) enum RandomDistribution {
    Binary,
    Alphanumeric,
}

pub(super) fn random_byte_stream(
    distribution: RandomDistribution,
    length: usize,
    seed: Option<i64>,
    span: Span,
    signals: Signals,
) -> PipelineData {
    let stream_type = match distribution {
        RandomDistribution::Binary => ByteStreamType::Binary,
        RandomDistribution::Alphanumeric => ByteStreamType::String,
    };

    const OUTPUT_CHUNK_SIZE: usize = 8192;
    let mut remaining_bytes = length;
    let mut seeded_rng = seed.map(super::seeded_rng);
    PipelineData::byte_stream(
        ByteStream::from_fn(span, signals.clone(), stream_type, move |out| {
            if remaining_bytes == 0 || signals.interrupted() {
                return Ok(false);
            }

            let bytes_to_write = std::cmp::min(remaining_bytes, OUTPUT_CHUNK_SIZE);

            match &mut seeded_rng {
                Some(rng) => extend_bytes(out, distribution, bytes_to_write, rng),
                None => extend_bytes(out, distribution, bytes_to_write, &mut rng()),
            }

            remaining_bytes -= bytes_to_write;

            Ok(true)
        })
        .with_known_size(Some(length as u64)),
        None,
    )
    .with_span(span)
}

/// Append `count` random bytes from `rng` to `out` using `distribution`.
fn extend_bytes(
    out: &mut Vec<u8>,
    distribution: RandomDistribution,
    count: usize,
    rng: &mut impl rand::Rng,
) {
    match distribution {
        RandomDistribution::Binary => {
            let start = out.len();
            out.resize(start + count, 0);
            rng.fill_bytes(&mut out[start..]);
        }
        RandomDistribution::Alphanumeric => out.extend(rng.sample_iter(Alphanumeric).take(count)),
    }
}
