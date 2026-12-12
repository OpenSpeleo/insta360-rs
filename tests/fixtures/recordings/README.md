# Real camera recordings

Store shared INSV samples here using camera names:

```text
tests/fixtures/recordings/x4.insv
tests/fixtures/recordings/x5.insv
tests/fixtures/recordings/x6.insv
```

Use a descriptive suffix for additional samples, such as `x5-underwater.insv`.
For recordings with paired files or chapters, retain all required files and use
their original filenames with the camera name as a prefix if needed. Record the
original filenames in the sample description.

INSV files in this directory use Git LFS. Install Git LFS, then run once per
checkout:

```sh
git lfs install --local
git lfs pull --include='tests/fixtures/recordings/*.insv,tests/fixtures/recordings/*.INSV'
```

After copying a recording here, add and verify it before committing:

```sh
git add tests/fixtures/recordings/x4.insv
git lfs status
git lfs ls-files
```

Commit the LFS pointer with the sample description. `git push` uploads the
recording through the LFS pre-push hook. Keep local LFS objects cached for
reuse. For a source-only clone, use
`GIT_LFS_SKIP_SMUDGE=1 git clone <repository-url>`; fetch recordings later with
the `git lfs pull` command above.

For each sample, document its source, redistribution permission or license,
camera model and firmware, recording mode, resolution/frame rate, bit depth,
environment, housing/accessories, original filenames, SHA-256, and intended test
coverage. Mark unknown details explicitly. Add only recordings permitted for
redistribution.

Recordings are excluded from published Rust and Python packages. Adding one does
not automatically enable real-media tests or qualify its camera/mode. See
[the testing strategy](../../../docs/testing.md#licensed-integration-corpus) for
the existing environment variables and recording-specific expectations.

## Insta360 X4 dual-lens video

`insta360-x4.insv` is the recording shared by the contributor to
[X4 support PR #15](https://github.com/OpenSpeleo/insta360-rs/pull/15). Its
original filename is `VID_20250727_171747_00_010.insv`. The original
distribution terms and the physical mounting setup are undocumented. The
recorded lens accessory is the X4 plastic guard. The scene is outdoors in air.
Firmware is `v1.8.30_build1`. File size is 182,373,634 bytes. SHA-256 is
`165429704d326efd8209b4fe953bce12ce6daaf513a36805b773d27b6503b9bb`.

The two full-range BT.709, 8-bit HEVC streams each contain 517 samples at
2880×2880 and 30000/1001 fps. Stereo AAC at 48 kHz contributes 807 packets. The
unboxed V3 trailer begins at byte 171,740,027. Its 25 directory slots identify
eight active records. Archive tests check all eight records, the directory, the
entire trailer including unused space, and the three packet streams.
[Record layouts](../../../docs/INSV_FORMAT.md#x4-auxiliary-records).

Strict decoding found damaged video access units near the beginning and at later
positions, damaged audio around 4.2 s, and discontinuous IMU rows. Inclusive
native frame intervals 40–99, 300–339 and 360–399 provide intact media for
sparse selection and preview. The 10.11–10.26 s interval provides five stitched
video frames and whole AAC packets for export tests. Packet-preserving
extraction covers the entire original file. Motion tests check the selected
interval and reject requests crossing damaged telemetry.

The recording also qualifies rolling shutter correction in the observed
dual-track sensor mode. Held-out feature rays from each physical lens test the
scan direction and timing against opposite-direction and shifted-time
alternatives. [Motion and readout evidence](../../../docs/stabilization.md).
