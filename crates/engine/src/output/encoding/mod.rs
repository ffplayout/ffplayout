//! Codec ownership and encoding are independent of delivery destinations.

use ffmpeg_next::{Error, error::EAGAIN};

pub(super) mod audio;
pub(super) mod video;
mod workers;
pub(super) use audio::AudioOutputStream;
pub(super) use video::VideoOutputStream;
pub(super) use workers::{EncodeFrame, EncodedPacket, EncodingWorkers};

mod profile;
pub(super) use profile::{EncodingProfile, RenditionParameters};

fn packet_received(result: Result<(), Error>) -> Result<bool, Error> {
    match result {
        Ok(()) => Ok(true),
        Err(Error::Other { errno: EAGAIN } | Error::Eof) => Ok(false),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encoder_drain_only_stops_normally_on_eagain_or_eof() {
        assert_eq!(packet_received(Ok(())), Ok(true));
        assert_eq!(
            packet_received(Err(Error::Other { errno: EAGAIN })),
            Ok(false)
        );
        assert_eq!(packet_received(Err(Error::Eof)), Ok(false));
        assert_eq!(
            packet_received(Err(Error::InvalidData)),
            Err(Error::InvalidData)
        );
        assert_eq!(packet_received(Err(Error::External)), Err(Error::External));
    }
}
