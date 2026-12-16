use std::sync::atomic::Ordering;

use anyhow::anyhow;
use ffmpeg_next::{Packet, Rational, Rescale, format, rescale};
use log::info;

use crate::{
    benchmark,
    input::diagnostics::LiveInputStage,
    output::forwarding::Session,
    utils::pipeline_queue::{POLL_INTERVAL, run_worker},
};

use super::{NO_TIMESTAMP, WorkerContext, read_rate::ReadRate};

fn live_disconnect_protocol(label: &str, error: ffmpeg_next::Error) -> Option<&'static str> {
    // Both protocols can report EIO on an orderly publisher stop and during
    // transport failures. The result indicates a disconnect, regardless of cause.
    if !matches!(
        error,
        ffmpeg_next::Error::Other {
            errno: ffmpeg_next::error::EIO
        }
    ) {
        return None;
    }

    match label.split_once("://")?.0 {
        "rtmp" | "rtmps" => Some("RTMP"),
        "srt" => Some("SRT"),
        _ => None,
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn run(
    context: WorkerContext,
    mut input: format::context::Input,
    mut read_rate: ReadRate,
    video_index: Option<(usize, Rational)>,
    audio_index: Option<(usize, Rational)>,
    audio_end_us: Option<i64>,
    last_video_dts: Option<i64>,
    prefetched: Vec<Packet>,
    routes: &[crate::playout::AudioRoute],
) {
    let WorkerContext {
        cfg,
        label,
        initial,
        control,
        video_packets,
        audio_packets,
        benchmark,
        diagnostics,
        progress,
        ..
    } = context;

    if let Some(benchmark) = benchmark {
        benchmark::activate(benchmark.clone());
    }
    run_worker(control, || {
        let mut prefetched = prefetched.into_iter();
        let mut forwarding =
            diagnostics.map(|input| Session::new(input.listener_id, &cfg.output_status));
        let mut wait_for_program_keyframe = false;
        loop {
            control.check()?;

            if video_packets.closed() && audio_packets.closed() {
                break;
            }

            let mut packet = Packet::empty();

            match prefetched.next() {
                Some(prefetched) => packet = prefetched,
                None => match packet.read(&mut input) {
                    Ok(()) => {}
                    Err(ffmpeg_next::Error::Eof) => break,
                    Err(ffmpeg_next::Error::Other { errno })
                        if errno == ffmpeg_next::error::EAGAIN =>
                    {
                        control.wait(POLL_INTERVAL)?;
                        continue;
                    }
                    Err(error) => {
                        if let Some(diagnostics) = diagnostics
                            && let Some(protocol) = live_disconnect_protocol(label, error)
                        {
                            info!(channel = cfg.channel_id.unwrap_or_default();
                                "Live listener #{} ({protocol}) input disconnected",
                                diagnostics.listener_id
                            );
                            // Drain received packets just as for EOF.
                            break;
                        }

                        return Err(anyhow!("reading input {label}: {error}"));
                    }
                },
            }

            if let Some(diagnostics) = diagnostics {
                diagnostics.set_stage(LiveInputStage::ReadingPacket);
                diagnostics.packet_received();
            }

            if let (Some(forwarding), Some(diagnostics)) = (&mut forwarding, diagnostics) {
                let active = forwarding.publish(&input, &packet);

                diagnostics.set_forwarding(active);
            }

            let (queue, track, time_base) = if video_index
                .is_some_and(|(index, _)| index == packet.stream())
            {
                (
                    video_packets,
                    0,
                    video_index.map(|(_, tb)| tb).unwrap_or(rescale::TIME_BASE),
                )
            } else if audio_index.is_some_and(|(index, _)| index == packet.stream()) {
                (
                    audio_packets,
                    1,
                    audio_index.map(|(_, tb)| tb).unwrap_or(rescale::TIME_BASE),
                )
            } else {
                if let Some((_, queue)) = routes.iter().find(|(index, _)| *index == packet.stream())
                {
                    let size = packet.size();

                    anyhow::ensure!(
                        queue.try_send(packet, size, None)?.is_none(),
                        "embedded audio exceeds copy interleave budget"
                    );
                }

                continue;
            };

            if video_packets.closed() {
                read_rate.finish(0);
            }

            if audio_packets.closed() {
                read_rate.finish(1);
            }

            if video_packets.closed() && audio_packets.closed() {
                break;
            }

            if queue.closed() {
                continue;
            }

            let pts_us = packet
                .dts()
                .or_else(|| packet.pts())
                .map(|pts| pts.rescale(time_base, rescale::TIME_BASE));
            read_rate.update(track, pts_us, control)?;
            let bytes = packet.size();
            let reached_video_end = track == 0
                && last_video_dts
                    .zip(packet.dts())
                    .is_some_and(|(last, dts)| dts >= last);
            let reached_audio_end = track == 1
                && !initial.source_timestamp_mode
                && audio_end_us.zip(pts_us).is_some_and(|(end, pts)| {
                    pts.saturating_add(packet.duration().rescale(time_base, rescale::TIME_BASE))
                        >= end
                });

            if queue.would_block(bytes, pts_us) {
                progress
                    .demux_blocked_track
                    .store(track as i64, Ordering::Release);
                control.notify_activity();
            }

            // A program decoder may be blocked by playout backpressure.
            // Keep reading for the independent forwarding consumers. If the
            // program queue drops video, restart it on the next keyframe.
            let sent = if let Some(forwarding) = &mut forwarding {
                let mut packet = packet;
                loop {
                    if track == 0 && wait_for_program_keyframe && !packet.is_key() {
                        break Ok(());
                    }

                    match queue.try_send(packet, bytes, pts_us) {
                        Ok(None) => {
                            if track == 0 {
                                wait_for_program_keyframe = false;
                            }

                            break Ok(());
                        }
                        Ok(Some(pending)) => {
                            if !forwarding.active() && forwarding.has_unseen_route() {
                                let active = forwarding.publish(&input, &pending);

                                if let Some(diagnostics) = diagnostics {
                                    diagnostics.set_forwarding(active);
                                }
                            }

                            if forwarding.active() {
                                if track == 0 {
                                    wait_for_program_keyframe = true;
                                }

                                break Ok(());
                            }

                            packet = pending;

                            if let Err(error) =
                                queue.wait_for_capacity(bytes, pts_us, POLL_INTERVAL)
                            {
                                break Err(error);
                            }
                        }
                        Err(error) => break Err(error),
                    }
                }
            } else {
                queue.send(packet, bytes, pts_us)
            };
            progress
                .demux_blocked_track
                .store(NO_TIMESTAMP, Ordering::Release);
            control.notify_activity();

            if let Err(error) = sent
                && !queue.closed()
            {
                return Err(error);
            }

            if reached_audio_end {
                audio_packets.close();
            }

            if reached_video_end {
                video_packets.close();
            }
        }

        Ok(())
    });
    video_packets.close();
    audio_packets.close();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rtmp_and_srt_eio_are_disconnects() {
        let io = ffmpeg_next::Error::Other {
            errno: ffmpeg_next::error::EIO,
        };
        for (url, protocol) in [
            ("rtmp://localhost/live/test", "RTMP"),
            ("rtmps://localhost/live/test", "RTMP"),
            ("srt://localhost:9000", "SRT"),
        ] {
            assert_eq!(live_disconnect_protocol(url, io), Some(protocol));

            for error in [
                ffmpeg_next::Error::InvalidData,
                ffmpeg_next::Error::Other {
                    errno: ffmpeg_next::error::EINVAL,
                },
            ] {
                assert_eq!(live_disconnect_protocol(url, error), None);
            }
        }
        for url in ["/tmp/clip.flv", "http://localhost/live.flv"] {
            assert_eq!(live_disconnect_protocol(url, io), None);
        }
    }
}
