//! By hand: `join OUT VIDEO_INIT AUDIO_INIT|- PIECE... [-- SOUND_PIECE...]`, to check a
//! joined file with a player.
#![allow(missing_docs)]

use std::fs::read;

use ndm_hls::{Rewrite, Side, join_init, rewrite_fragment};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [out, video_init, audio_init, rest @ ..] = args.as_slice() else {
        return Err("join OUT VIDEO_INIT AUDIO_INIT|- PIECE... [-- SOUND_PIECE...]".into());
    };
    let split = rest.iter().position(|a| a == "--").unwrap_or(rest.len());
    let video = &rest[..split];
    let audio = rest.get(split + 1..).unwrap_or_default();
    let (mut file, joiner) = if audio_init == "-" {
        (read(video_init)?, None)
    } else {
        let (init, joiner) = join_init(&read(video_init)?, &read(audio_init)?)?;
        (init, Some(joiner))
    };
    let mut sequence = 1;
    for n in 0..video.len().max(audio.len()) {
        for (side, list) in [(Side::Video, video), (Side::Audio, audio)] {
            let Some(path) = list.get(n) else { continue };
            let how = Rewrite {
                source_offset: 0,
                track: joiner.map(|j| j.track(side)),
            };
            file.extend(rewrite_fragment(&read(path)?, how, &mut sequence)?);
        }
    }
    std::fs::write(out, file)?;
    Ok(())
}
