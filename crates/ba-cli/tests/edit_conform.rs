//! The shipping command, including an independent stream-clock oracle.
use image::{Rgb, RgbImage};
use serde_json::{Value, json};
use std::{fs, process::Command};

#[test]
fn help_exposes_the_recipe_without_a_session() {
    let out = Command::new(env!("CARGO_BIN_EXE_ba"))
        .args(["edit", "help", "conform"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let answer: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(answer["example"]["clips"][0]["images"], "frames/*.png");
    assert_eq!(answer["example"]["audio"]["pad_to_video"], true);
}

#[test]
#[ignore = "requires the bundled FFmpeg SDK and independent ffprobe"]
fn ordered_png_hold_and_trim_fade_pad_match_both_clocks() -> Result<(), Box<dyn std::error::Error>>
{
    let d = tempfile::tempdir()?;
    let root = d.path();
    fs::create_dir(root.join("frames"))?;
    for (frame, grey) in [(10, 200), (9, 40), (11, 140)] {
        RgbImage::from_pixel(96, 64, Rgb([grey; 3]))
            .save(root.join(format!("frames/jet{frame}.png")))?;
    }
    let mut wav = hound::WavWriter::create(
        root.join("track.wav"),
        hound::WavSpec {
            channels: 1,
            sample_rate: 48000,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        },
    )?;
    for i in 0..48_000 * 19 {
        let value = if i < 12000 {
            0
        } else {
            ((i as f64 * 0.1).sin() * 5000.) as i16
        };
        wav.write_sample(value)?;
    }
    wav.finalize()?;
    fs::write(
        root.join("cut.json"),
        serde_json::to_vec(&json!({
            "clips":[{"images":"frames/jet*.png","range":[9,11],"hold_frames":466}],
            "audio":{"path":"track.wav","trim_start":0.25,"trim_end":18.37,"fade_out_ms":25,"pad_to_video":true}
        }))?,
    )?;
    let run = |args: &[&str]| -> Value {
        let out = Command::new(env!("CARGO_BIN_EXE_ba"))
            .current_dir(root)
            .args(["edit"])
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{} {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).unwrap()
    };
    let result = run(&[
        "conform",
        "--size",
        "96x64",
        "--rate",
        "24/1",
        "--args",
        "@cut.json",
    ]);
    let movie = std::path::Path::new(result["directory"].as_str().unwrap()).join("sdr.mp4");
    let probe = Command::new("ffprobe").args(["-v","error","-count_frames","-show_entries",
        "stream=codec_name,start_pts,duration,duration_ts,time_base,nb_read_frames,avg_frame_rate:format=duration",
        "-of","json"]).arg(&movie).output()?;
    assert!(
        probe.status.success(),
        "{}",
        String::from_utf8_lossy(&probe.stderr)
    );
    let info: Value = serde_json::from_slice(&probe.stdout)?;
    let streams = info["streams"].as_array().unwrap();
    assert_eq!(streams.len(), 2);
    for stream in streams {
        assert_eq!(stream["start_pts"], 0);
        assert_eq!(stream["duration"], "19.500000");
        match stream["codec_name"].as_str().unwrap() {
            "h264" => {
                assert_eq!(stream["nb_read_frames"], "468");
                assert_eq!(stream["avg_frame_rate"], "24/1");
            }
            "aac" => {
                assert_eq!(stream["time_base"], "1/48000");
                assert_eq!(stream["duration_ts"], 936_000);
            }
            _ => panic!("unexpected stream {stream}"),
        }
    }
    assert_eq!(info["format"]["duration"], "19.500000");
    let t = ba_edit::Project::open(root)?.snapshot()?;
    let mut y = Vec::new();
    let pcm = ba_edit::codec::decode(
        &movie,
        ba_edit::Profile::Sdr.video(&t),
        468,
        936000,
        |_, planes| {
            y.push(planes[0][0]);
            Ok(())
        },
    )?;
    assert!(y[0] < 80 && y[1..].iter().all(|&l| l > 150));
    let peak = |start: usize, end: usize| {
        pcm[start * 2..end * 2]
            .iter()
            .copied()
            .map(f32::abs)
            .fold(0., f32::max)
    };
    assert!(peak(100, 6000) > 0.07);
    assert!(peak(868000, 868500) > 0.07);
    assert!(peak(869600, 869760) < 0.04);
    // Allow AAC's transform window at the cut; the padded tail must decode silent.
    assert!(peak(872000, 936000) < 0.0001);
    assert_eq!(run(&["verify"])["movies"][0]["samples"], 936_000);
    assert!(
        run(&["sheet"])["contact"]
            .as_str()
            .is_some_and(|p| std::path::Path::new(p).is_file())
    );
    Ok(())
}
