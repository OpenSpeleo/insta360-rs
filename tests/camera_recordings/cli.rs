//! Exercise the public CLI and inspect its published files with an independent FFmpeg executable.
use super::*;
use std::{
    fs,
    path::Path,
    process::{Command, Output},
};

fn seconds(us: u64) -> String {
    format!("{}.{:06}", us / 1_000_000, us % 1_000_000)
}
fn invoke(source: &Path, cmd: &str, out: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_insta360-rs"))
        .arg(cmd)
        .arg(source)
        .arg(out)
        .args(["--backend", "cpu", "--width", "256"])
        .args(args)
        .output()
        .unwrap()
}
fn run(source: &Path, cmd: &str, out: &Path, args: &[&str]) {
    let result = invoke(source, cmd, out, args);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert!(String::from_utf8_lossy(&result.stdout).contains("stitch backend: cpu"));
}
fn frame(dir: &Path, key: String) -> image::RgbImage {
    let frame = image::open(dir.join(key)).unwrap().to_rgb8();
    assert_eq!(frame.dimensions(), (256, 128));
    frame
}
fn ordinals(list: &[u64]) -> String {
    list.iter()
        .map(u64::to_string)
        .collect::<Vec<_>>()
        .join(",")
}
fn indexed(index: u64) -> String {
    format!("frame_{index:08}.png")
}
fn stamped(us: u64) -> String {
    format!("frame_{us:016}.png")
}

fn stills(recording: &Recording, expectations: &Sdk, source: &Path, base: &Path) {
    let selects = expectations
        .native_frames
        .iter()
        .map(|f| f.ordinal)
        .collect::<Vec<_>>();
    let index = *selects.last().unwrap();
    let us = micros(index, recording.fps);
    let images = base.join("indices");
    let timed = base.join("timestamp");
    run(
        source,
        "export-frames",
        &images,
        &["--indices", &ordinals(&selects), "--stabilization", "off"],
    );
    run(
        source,
        "export-frames",
        &timed,
        &["--timestamps", &seconds(us), "--stabilization", "off"],
    );
    let target = frame(&images, indexed(index));
    assert_ne!(target, frame(&images, indexed(selects[0])));
    assert_eq!(target, frame(&timed, stamped(us)));
    let readout = match recording.motion.as_str() {
        "global_readout" | "scoped_readout" => "required",
        "global_only" => "auto",
        unknown => panic!("unknown stabilization contract {unknown}"),
    };
    for mode in ["direction-lock", "flow-state"] {
        let output = base.join(mode);
        run(
            source,
            "export-frames",
            &output,
            &[
                "--indices",
                &index.to_string(),
                "--stabilization",
                mode,
                "--rolling-shutter",
                readout,
            ],
        );
        assert_ne!(frame(&output, indexed(index)), target);
    }
    if readout == "auto" {
        let output = base.join("unqualified-readout");
        let failed = invoke(
            source,
            "export-frames",
            &output,
            &[
                "--indices",
                &index.to_string(),
                "--stabilization",
                "direction-lock",
                "--rolling-shutter",
                "required",
            ],
        );
        assert!(!failed.status.success());
        assert!(String::from_utf8_lossy(&failed.stderr).contains("rolling-shutter"));
        assert!(!output.join(indexed(index)).exists());
    }
}
fn damage(recording: &Recording, scope: &Damage, source: &Path, base: &Path) {
    let clean = base.join("sparse-clean");
    run(
        source,
        "export-frames",
        &clean,
        &[
            "--indices",
            &ordinals(&scope.clean_ordinals),
            "--stabilization",
            "off",
        ],
    );
    for &ordinal in &scope.clean_ordinals {
        let us = micros(ordinal, recording.fps);
        let single = base.join("sparse-timed");
        run(
            source,
            "export-frames",
            &single,
            &["--timestamps", &seconds(us), "--stabilization", "off"],
        );
        assert_eq!(
            fs::read(clean.join(indexed(ordinal))).unwrap(),
            fs::read(single.join(stamped(us))).unwrap()
        );
    }
    for (name, selection, mode, reason) in [
        (
            "bad-video",
            vec![scope.damaged_video_ordinal],
            "off",
            "paired decoding",
        ),
        (
            "cross-gap",
            scope.motion_gap_ordinals.clone(),
            "direction-lock",
            "continuous gyro coverage",
        ),
    ] {
        let output = base.join(name);
        let failed = invoke(
            source,
            "export-frames",
            &output,
            &["--indices", &ordinals(&selection), "--stabilization", mode],
        );
        assert!(!failed.status.success(), "damaged input reported success");
        assert!(String::from_utf8_lossy(&failed.stderr).contains(reason));
        for ordinal in selection {
            assert!(!output.join(indexed(ordinal)).exists());
        }
    }
}
fn inspect(path: &Path, args: &[&str]) -> Value {
    let out = Command::new("ffprobe")
        .args(["-v", "error"])
        .args(args)
        .args(["-of", "json"])
        .arg(path)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap()
}
fn audio(path: &Path, ignore_editlist: bool) -> Vec<(i64, i64, String)> {
    inspect(
        path,
        &[
            "-ignore_editlist",
            if ignore_editlist { "1" } else { "0" },
            "-select_streams",
            "a:0",
            "-show_packets",
            "-show_data_hash",
            "sha256",
            "-show_entries",
            "packet=pts,duration,data_hash",
        ],
    )["packets"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| {
            (
                p["pts"].as_i64().unwrap(),
                p["duration"].as_i64().unwrap(),
                p["data_hash"].as_str().unwrap().to_string(),
            )
        })
        .collect()
}
fn movie(recording: &Recording, selection: &Movie, source: &Path, base: &Path) {
    let movie = base.join("panorama.mp4");
    run(
        source,
        "export-video",
        &movie,
        &[
            "--start",
            &seconds(selection.start_us.try_into().unwrap()),
            "--duration",
            &seconds(selection.duration_us.try_into().unwrap()),
            "--stabilization",
            "off",
            "--audio",
            "copy",
            "--media-acceleration",
            "software",
        ],
    );
    let probe=inspect(&movie,&["-count_frames","-show_entries","stream=codec_tag_string,width,height,nb_read_frames,time_base,avg_frame_rate,channels,sample_rate"]);
    let streams = probe["streams"].as_array().unwrap();
    assert_eq!(streams.len(), 2);
    let video = &streams[0];
    let audio_stream = &streams[1];
    assert_eq!(video["codec_tag_string"], "hvc1");
    assert_eq!(video["width"], 256);
    assert_eq!(video["height"], 128);
    // First included native video sample is the MOV origin. Bound the
    // audio against the requested interval, then rescale that origin.
    let fps = i64::from(recording.fps[0]);
    let period = i64::from(recording.fps[1]) * 1_000_000;
    let first = (selection.start_us * fps + period - 1) / period;
    let end_us = selection.start_us + selection.duration_us;
    let end = (end_us * fps + period - 1) / period;
    assert_eq!(video["nb_read_frames"], (end - first).to_string());
    // The export clock is rounded to microseconds. A clip'expectations average rate
    // can differ by one final tick even though every native PTS is correct.
    let frames = inspect(
        &movie,
        &[
            "-select_streams",
            "v:0",
            "-show_frames",
            "-show_entries",
            "frame=pts:stream=time_base",
        ],
    );
    let (num, den) = frames["streams"][0]["time_base"]
        .as_str()
        .unwrap()
        .split_once('/')
        .unwrap();
    let num: i64 = num.parse().unwrap();
    let den: i64 = den.parse().unwrap();
    let video_frames = frames["frames"].as_array().unwrap();
    assert_eq!(video_frames.len() as i64, end - first);
    let source_us = |frame: i64| (frame * period + fps / 2) / fps;
    for (i, frame) in video_frames.iter().enumerate() {
        let us = source_us(first + i as i64) - source_us(first);
        let delta = frame["pts"].as_i64().unwrap() * num * 1_000_000 - us * den;
        assert!(
            delta.abs() <= num * 1_000_000,
            "frame {i} exceeds one output clock tick"
        );
    }
    let audio_tb = recording
        .streams
        .iter()
        .find(|stream| stream.kind == "audio")
        .unwrap()
        .time_base;
    assert_eq!(audio_stream["codec_tag_string"], "mp4a");
    assert_eq!(
        audio_stream["time_base"],
        format!("{}/{}", audio_tb[0], audio_tb[1])
    );
    assert_eq!(audio_stream["channels"], 2);
    let (num, den) = (i64::from(audio_tb[0]), i64::from(audio_tb[1]));
    let origin = (first * i64::from(recording.fps[1]) * den + fps * num / 2) / (fps * num);
    let copied = audio(source, false)
        .into_iter()
        .filter(|(pts, dur, _)| {
            pts * num * 1_000_000 >= selection.start_us * den
                && (pts + dur) * num * 1_000_000 <= end_us * den
        })
        .map(|(pts, dur, digest)| (pts - origin, dur, digest))
        .collect::<Vec<_>>();
    assert!(!copied.is_empty());
    // Check the edit-list presentation timestamps and the stored sample durations
    // separately. FFmpeg 6 computes the last edited duration from the unshifted
    // track length, subtracting the initial empty edit from the last AAC sample.
    let presented = audio(&movie, false);
    let samples = audio(&movie, true);
    assert_eq!(presented.len(), copied.len());
    assert_eq!(samples.len(), copied.len());
    for (((pts, _, digest), (_, duration, sample_digest)), expected) in
        presented.into_iter().zip(samples).zip(copied)
    {
        assert_eq!(digest, sample_digest);
        assert_eq!((pts, duration, digest), expected);
    }
}

#[test]
#[ignore = "requires hydrated recording corpus"]
fn lfs_recording_cli() {
    for_each_recording(|recording| {
        let expectations = sdk(recording);
        let source = recording.path();
        let dir = tempfile::tempdir().unwrap();
        stills(recording, &expectations, &source, dir.path());
        movie(recording, &expectations.movie, &source, dir.path());
        if let Some(scope) = expectations.damage {
            damage(recording, &scope, &source, dir.path());
        }
        assert!(fs::read_dir(dir.path()).unwrap().all(|e| !e
            .unwrap()
            .file_name()
            .to_string_lossy()
            .contains("insta360-rs-part")));
    });
}
