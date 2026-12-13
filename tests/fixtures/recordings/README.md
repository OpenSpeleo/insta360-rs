# Real camera recordings

The [corpus catalog](../recordings.json) lists the original recordings used by
the SDK and FrameForge. After installing Git LFS, run the following command from
the SDK root to fetch the recordings and verify their sizes and hashes.

```sh
python3 scripts/ci/hydrate-lfs.py
```

The `sdk.metadata_capture` reference pairs an original video ordinal with the
two physical lens exposure timestamps in microseconds. These observations use
the original little-endian timestamp and shutter rows in records 4 and 12, the
frame-table anchor, and the capture's lens ordering. X4 and X5 share the primary
exposure table. X6 lens A uses record 12 and lens B uses record 4.

## Register a recording

Add the originals as LFS files in this directory. Give the capture one
lowercase, hyphen-separated ID in `layouts` in the
[corpus catalog](../recordings.json). Use unique filenames across platforms.
Preserve camera pair markers when testing automatic sibling discovery.

List `chapters` in timeline order. Each chapter contains one original or two
simultaneous lens files, primary first. Each file has a `name`, a `split`
declaration, a `group` observation and a `realtime_clock` expectation. Use
`null` for absent group or split declarations. For a group record the raw
capture type, submedia index, total and whether the identity is populated. The
tests compare the identities in memory. Keep camera identifiers and serial
numbers out of the catalog. Set `discover` when selecting any one original must
reconstruct the entire layout. Set `complete` from independent coverage
evidence. The submedia total includes previews.

For a single original with packet, optical, media and desktop references, add
the matching ID to `recordings`. Core, media, CLI, installed bindings and
FrameForge use that entry. For layouts that qualify only file association,
including multi-file captures, set `layout_only` to true and omit the media
entry. A passing association test does not qualify decoding or rendering. All
files come from `INSTA360_RS_RECORDINGS_DIR`. For a single original,
`INSTA360_RS_<ID>_SAMPLE` can override the path using uppercase and underscores.
Git LFS object IDs and sizes come from the committed pointers.

When publishing a new recording from a checkout without a Git LFS pre-push hook,
run `git lfs push origin HEAD` before pushing the SDK commit. CI fetches the
original bytes from the SDK remote.

Record independent packet, trailer, native pixel and optical observations in the
entry. The SDK and FrameForge sections describe their distinct output contracts.
Register a physical-reference test when the camera introduces a new sensor or
optical convention. Document the source, original filename, redistribution
permission, recording mode, environment and accessories. Mark unknown details
explicitly. Add only recordings permitted for redistribution. Verify the staged
object with `git lfs status` and commit the pointer with its catalog entry.
Published packages exclude the recordings.
[Qualification commands](../../../docs/testing.md#licensed-integration-corpus).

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

## Insta360 X5 dual-lens video

`insta360-x5.insv` is the supplied original `VID_20181001_190305_00_005.insv`.
Firmware is `v1.13.21_build1`. File size is 85,381,451 bytes. SHA-256 is
`6f70cfff94c4a3eac8075aa8c8d242e371a1602732a23e6788792cae39deee49`. The recorded
optical state selects the X5 Pro underwater setup. Physical mounting and
redistribution terms are undocumented.

Both 3840×3840 full-range BT.709 HEVC streams contain 86 eight-bit frames at
30000/1001 fps. There are 131 stereo AAC packets at 48 kHz and one four-byte
`tmcd` packet. The ordinary boxed V3 trailer starts at byte 74,934,492. Its ten
active records include 3,744 compact gyro samples and 112 primary exposure rows.

## Insta360 X6 dual-lens video

`insta360-x6.insv` is a byte-for-byte copy of the locally supplied
`VID_20261101_141944_00_001.insv`. The camera reports firmware `v1.2.36`. The
capture environment, housing, accessories and redistribution terms are
undocumented. File size is 136,210,670 bytes. SHA-256 is
`c60c610d214dc728ea0206a190b0bf6c94bd2302e403fe7750ebae99d620c572`.

Each 1920×1920 lens track contains 324 frames of 10-bit HEVC at 30000/1001 fps.
The 10.81-second recording also contains 506 AAC packets. Use this original to
check packet preservation and the boxed V3 trailer boundary. Its `inst` box
contains ten zero bytes before the indexed ExtraInfo region. The parser uses the
terminal size to locate the directory origin and validates the prefix against
the enclosing box. Lossless unpack preserves the whole box, including its header
and padding. The twelve active records include 11,881 gyro rows, two channels of
324 exposure samples each, and an indexed, zero-length anchor record. Global
stabilization uses the measured raw IMU orientation. Both lenses have
independent exposure timestamps. The measured 19.52 ms top-to-bottom sweep
qualifies rolling-shutter correction on both physical lenses in this mode.
[Motion qualification](../../../docs/stabilization.md).
