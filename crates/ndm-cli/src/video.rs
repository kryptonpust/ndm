//! `ndm get --dry-run` on a video in pieces: the qualities it offers.

use std::process::ExitCode;

use anyhow::Result;
use ndm_client::Client;
use ndm_proto::InspectVideoRequest;
use ndm_types::JobRequest;
use ndm_view::video::{Video, length_text};

use crate::progress::human_bytes;

/// List what the video behind `req` offers, or say why it cannot be taken.
pub async fn list(client: &Client, req: &JobRequest) -> Result<ExitCode> {
    let url = req.source.display();
    let info = client
        .inspect_video(&InspectVideoRequest {
            url: url.clone(),
            headers: req.headers.clone(),
            cookies: req.cookies.clone(),
        })
        .await?;
    let sizes: Vec<_> = info
        .qualities
        .iter()
        .map(|q| (q.height, q.estimated_bytes.filter(|&n| n > 0)))
        .collect();
    let strings = ndm_view::Strings::en_us();
    let video = match Video::new(&strings, url, None, info) {
        Ok(v) => v,
        Err(why) => {
            eprintln!("{why}");
            return Ok(ExitCode::FAILURE);
        }
    };
    let name = video.name().unwrap_or("video");
    match video.seconds() {
        0 => println!("{name}"),
        secs => println!("{name}  {}", length_text(secs)),
    }
    for (height, size) in sizes {
        let label = height.map_or_else(|| "only one".to_owned(), |h| format!("{h}p"));
        let size = size.map_or_else(String::new, |n| format!("up to {}", human_bytes(n)));
        println!("{}", format!("{label:<8}  {size}").trim_end());
    }
    Ok(ExitCode::SUCCESS)
}
