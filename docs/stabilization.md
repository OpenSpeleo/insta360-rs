# Camera attitude and sensor readout

The file-backed stabilization path combines camera-clock exposure mapping,
camera-specific IMU axes, gravity-referenced attitude, and independent readout
poses for the two source lenses. It does not claim to reproduce the proprietary
Insta360 FlowState filter. The existing relative gyro primitives remain useful
for callers that already have calibrated, correctly timed motion data.

## File requirements

The renderer resolves motion from the current lens offset, compact raw IMU
layout and ranges, presentation tables, exposure data and the selected interval.
It uses the source lens before any accessory conversion. It reads current V1
first, followed by V6, V3 and V2. Current and original offsets must agree on the
gyro mapping. A missing current source, conflicting copies or an unmapped lens
version cannot establish a usable camera basis for rendering. With all optical
data absent, the standalone sample normalizer uses the base mapping of ONE, ONE
R/RS, ONE X or ONE X2 and otherwise assumes type 145. See the
[source selector and worker measurements](studio-reference.md).

An unknown camera keeps its recorded identity. The resolver uses a shared lens
mapping when each registered interpretation agrees. For an unregistered lens on
an unknown camera it uses the common panoramic mapping for lens version 0
(type 147) or versions 1 and 4 (type 145). These are processing assumptions. The
renderer reports use of shared orientation for unknown cameras and non-145 axes.
No model or firmware match to a test recording is required.

For a simultaneous two-file recording, native motion qualification checks the
capture-offset version (field 136) on both lenses. Unsupported or malformed
declarations disqualify the motion basis. The decoder still exposes raw frames.
A shared rolling-shutter duration requires a primary field 25 value. The other
file may omit it, but if present it must decode and agree with the primary. A
disagreement disables readout correction while leaving otherwise valid global
motion available. A corrupt duration on either lens is an input error for
automatic and required correction. The SDK checks that each half-sweep fits the
exact camera clock before comparing durations. With correction off, field 25 is
unused. Valid exposure and IMU timing still support global stabilization and
motion observations. The SDK applies this rule again when a caller reuses a
profile. Generated X5 recordings in `tests/decoded_layouts.rs` exercise both
file orders. These checks enforce consistency between SDK inputs. The Studio
descriptor establishes the field types only.

FlowState and Direction Lock apply the selected gyro axes followed by the shared
half-turn into projector coordinates. This bridge has physical optical
measurements for type 145 on X4, X5 and X6. Other mappings use the same
projector convention. The independent axis vectors in
`tests/studio_reference.rs` exercise each supported mapping. For example, X4 Air
lens suppliers 131 and 142 select type 147 at version 0 and type 145 at versions
1 and 4. Version 2 lacks an axis mapping. The underlying file fusion uses
20-byte raw records and microsecond clocks. Standalone common-record decoding
uses 56-byte samples and a separate millisecond clock.

The SDK exposes [Studio motion stages](studio-reference.md) and
[V6 projection](studio-projection.md) separately. These take explicitly resolved
inputs. Neither Studio mode can render until the complete mapping from a
recording to its output pose and pixels is established.

## Coordinates and units

`MotionSample` angular velocity is radians/second. The compact raw record stores
unsigned 16-bit axes centered at 32768. Acceleration is specific force in
multiples of standard gravity, and the recorded full-scale ranges must be
present and positive:

```text
a_raw[g]     = (encoded_accel - 32768) * accelerometer_range_g / 32768
w_raw[rad/s] = (encoded_gyro - 32768) * gyro_range_deg_s / 32768 * pi/180

a_gyrostab = (-a_raw.y, a_raw.z, -a_raw.x)
w_gyrostab = (-w_raw.y, w_raw.z, -w_raw.x)

gyrostab_to_projector = diag(-1, +1, -1)  # proper 180-degree rotation about Y
a_body = (a_raw.y, a_raw.z, a_raw.x)
w_body = (w_raw.y, w_raw.z, w_raw.x)
```

`X5MotionProfile` applies the complete raw-to-projector conversion and preserves
timestamps. The vendor implementation's `AlignAxes` output is an intermediate
stabilizer frame; it cannot be inserted directly into the calibrated projector.
Its missing half-turn reverses the signs of physical rotation about two camera
axes, so stabilization amplifies their motion. Both acceleration and angular
velocity must cross the same proper frame conversion. The body basis is
right-handed: forward X, left Y, up Z. The equirectangular renderer uses
`(cos(lat)*cos(lon), -cos(lat)*sin(lon), sin(lat))` in this basis. A stationary
upright sensor therefore supplies body specific force `(0,0,1)` from raw +X. Its
gravity vector points in the opposite direction.

The intermediate conversion comes from static analysis of the vendor
implementation. The additional projector mounting is independently established
by the independent X5 optical motion reference. Neither a free fitted mounting
matrix nor a timing adjustment is used. The measured vectors and their source
timestamps are retained in `tests/fixtures/x5_optical_motion.json` so future
axis changes must agree with physical image observations as well as synthetic
quaternion tests.

The per-lens calibrated `r_c_b_` rotation is applied when projecting a body ray
into a fisheye. Applying its Euler fields to the IMU again would mix sensor
normalization with optical projection. No unit-specific transform from the
comparison script is embedded here. X5 optical setup conversion preserves these
extrinsics, and track reversal assigns decoded streams to calibrated lens slots;
neither operation changes the projector body basis.

The X4 and X6 image measurements invert the recorded current V6 offset
independently of the SDK. For angles `(a, b, c)` in recording order, let
`Q = Ry(b + 90°) Rz(a) Rx(c)`. Including the projector half-turn, body-to-lens
rotation is `Q Rx(180°)` for slot 0 and `Q Ry(180°)` for slot 1. The generator
applies the inverse of each product to the corresponding unprojected rays. See
the [Studio mounting measurements](studio-projection.md).

## X6 motion qualification

The X6 LFS recording qualifies global Direction Lock and Horizon stabilization
for its dual 1920×1920 HEVC mode at 30000/1001 fps. Its firmware is v1.2.36,
with identity track transforms, reverse lens order, a centered 7680×7680 sensor
crop and compact raw IMU data. The two exposure records supply independent
shutters and camera clocks. Frame preparation checks their coverage against both
lens presentation tables.

Forward/backward feature tracking in the two fisheyes provided 63 nonoverlapping
three-frame rotation measurements. Image rays were recovered with the recorded
lens calibration. Of 48 signed raw-axis permutations, the mapping (Y, Z, X) won
on both alternating sets of windows. Its median angular error on 31 held-out
windows was 0.09 degrees, compared with 0.38 degrees for the next candidate.
Door and window edges established the vertical in the first frame independently
of the IMU. This direction differed by 0.43 degrees from the mean specific force
within 250 ms of the first lens-0 exposure center. The real-motion regression
checks the prepared attitude against these image measurements.
[Image measurements](../tests/fixtures/x6_optical_motion.json) and
[reproduction steps](../tests/reference/README.md#x6-image-derived-motion).

The camera reports a 19.52 ms active-image sweep. Each physical lens scans top
to bottom around its own exposure center. On 15 fixed held-out high-motion
windows decoded at 1440×1440, the centered sweep reduced median feature error to
0.867 of the global-pose baseline on physical lens 0 and 0.721 on lens 1.
Reversing the sweep raised those ratios to 1.231 and 1.376. Clock assignment
follows the recorded track order. The optical comparison alone does not
distinguish the two exposure clocks.

Auto and Required both apply the measured sweep in this capture mode. The
recording supplies the exposure clocks and sensor duration at runtime. See the
[reference measurements](../tests/reference/README.md#x6-image-derived-motion).

## X4 motion qualification

X4 compact-raw recordings use the same body axes as X5. Eight optical camera
rotations in [the X4 motion reference](../tests/fixtures/x4_optical_motion.json)
come from the two physical HEVC tracks of the LFS recording. The measurements
track central scene features forward and backward across three frames, unproject
the measured coordinates through the recorded V6 lens and centered crop, and fit
a rigid rotation to the paired rays. This uses the recorded source lens 71
before any guard conversion. The reference includes positive and negative
rotation about each axis, with at least 630 accepted image matches per interval.
Tests compare the prepared pose change against each optical estimate within one
degree. They read the actual gyro and the exposure timestamps aligned to the
source frame tables.

Whole-recording preparation checks every IMU observation. A single-chapter still
or video interval can use a continuous run whose camera timestamps cover every
requested exposure. Preparation keeps each original 20-byte observation in
order, splits at saturated samples, invalid timestamps and gaps exceeding the
fusion limit, and requires one covering run. A second multi-sample run that
overlaps any part of the request makes the result ambiguous. A lone row can
contradict a measurement at the same recorded tick. A lone off-grid timestamp
does not establish a second interpolation interval. The X4 recording has
continuous telemetry. Regression tests inject malformed timestamps and one
isolated plausible tick into a temporary copy to exercise these failure paths.
Per-frame metadata takes a more conservative approach: it splits raw runs on
either side of any contested tick. A run following damage establishes its own
heading and reports that fact. Seeking elsewhere in the same run preserves the
heading. An interval across a break fails. Correction never extrapolates a pose
beyond the retained run. Large reads and attitude storage retain the existing
per-chapter limits.

Fusion first tries the pre-roll, or the ordinary window after a break. Only when
it has no coherent gravity interval does the search extend into up to four
seconds of that same run. The direction and acceleration gates and minimum
contiguous duration apply in both windows.

### Native X4 sensor readout

Both lenses of the X4 reference scan from the top of the decoded image to the
bottom. Tag 25 gives an 8.956889 ms active-image sweep. Exposure end time minus
half the shutter duration plus the recorded gyro adjustment gives the center-row
time. The first and last rows lie half a sweep on either side. In this file tag
130 is absent, and both native video track display matrices are identity.

File preparation checks native display matrices and accepts a missing rotation
declaration when the matrices establish identity. Correction requires valid
sensor crop and exposure-clock metadata, a finite recorded sweep, and telemetry
coverage spanning each sensor readout. Codec, dimensions, cadence and firmware
labels do not select the algorithm. Missing requirements report the specific
unavailable input, while correction Off retains global stabilization when its
own inputs are valid.

The physical algorithm test prepares the source with required readout through
the public file-backed path. It evaluates the resulting per-lens pose tables
against independent image rays. Input-contract regressions vary firmware and
resolution, then reject malformed layouts, rotations, crop, duration and missing
exposure records.

The [independent generator](../scripts/ci/generate-readout.py) authenticates the
source against its LFS SHA-256. The original selection considered pairs three
frames apart across the 558 frames, required at least 192 tracked matches in
each lens and took twelve non-overlapping intervals with the largest change in
angular velocity before evaluating image residuals. The generator keeps the same
start ordinals across calibration changes
(`65, 74, 119, 132, 315, 334, 338, 356, 402, 424, 441, 508`). The eight optical
rotations start at ordinals 119 through 424 in this list.

It tracks corners forward and backward at 720×720 grayscale. The X4 reference
maps each coordinate `p` to `p × 5760 / 720` in the active image, then adds the
centered crop origin `(1120, 120)` on the 8000×6000 lens sensor. The unit rays
are in projector body coordinates. Row fractions are `(y + 0.5) / 720` in
decoded texture coordinates. Calibrated lenses 0 and 1 correspond to video
streams 1 and 0.

Motion of the camera through the scene produces parallax. For each interval,
lens and timing hypothesis, the generator fits the camera translation direction
to the even-indexed correspondences. It makes the component of largest magnitude
positive to fix the arbitrary eigenvector sign. It withholds 96 odd-indexed
matches for scoring. For the first ray `a`, the second ray rotated into the
first frame `b`, and the fitted translation direction `t`, each residual is
`|(b × a) · t| / max(0.05, |a × t|)`. The denominator floor limits sensitivity
to rays nearly parallel to the translation. The table gives the median across
intervals of each interval's median residual divided by its no-sweep median.
Smaller values fit the observed image motion better.

| Row timing hypothesis                     | Lens 0 | Lens 1 |
| ----------------------------------------- | -----: | -----: |
| No sweep                                  |  1.000 |  1.000 |
| Top to bottom, centered                   |  0.867 |  0.861 |
| Bottom to top, centered                   |  1.369 |  1.233 |
| Top to bottom, sweep ends at the anchor   |  1.194 |  1.522 |
| Top to bottom, sweep begins at the anchor |  1.584 |  1.289 |

The regression checks direction and phase. Centered forward readout must improve
on global motion, reverse readout must worsen it, and both shifted hypotheses
must exceed the centered forward residual by at least 5%. These are effect-size
requirements for this scene. Other firmware and sensor modes require their own
input assessment.

The [75,192-byte reference](../tests/fixtures/x4-readout-vectors.bin) contains
12 consecutive blocks without a file header. Each begins with a little-endian
`u16` start ordinal, followed by lens 0 then lens 1. Each lens block stores five
translation directions as `[5][3]` little-endian `f32` in table order, then 96
`[8]` little-endian `f32` records. Each record holds the first and last XYZ unit
rays and the corresponding two row fractions. The end ordinal is the start plus
three. The Rust regression evaluates the per-lens pose-table algorithm against
these withheld rays, the actual exposure clocks and the raw IMU. The
differential readout test excludes gravity feedback during these short
comparisons. The separate absolute orientation and still export tests include
the normal gravity correction.

With the LFS recording hydrated, the following command reproduces the reference
using FFmpeg 8.1.2 and the Python packages pinned in the script.

```sh
uv run scripts/ci/generate-readout.py x4 --output /tmp/x4-readout-vectors.bin \
  --motion-output /tmp/x4-optical-motion.json
cmp /tmp/x4-readout-vectors.bin tests/fixtures/x4-readout-vectors.bin
cmp /tmp/x4-optical-motion.json tests/fixtures/x4_optical_motion.json
```

## Attitude and targets

The lower-level `Stabilizer` is a relative gyro integrator with Y-up heading; it
does not consume gravity or infer X5 mounting. Its linearly interpolated angular
rates are integrated with bounded substeps, retaining rotations over 180 degrees
between observations, and it caps stored poses at five million. Unlike
`AttitudeTrack`, lookup outside its sample interval clamps to the nearest
endpoint. Pass body-axis, camera-clock samples through `AttitudeTrack` for the
Z-up file renderer. `Orientation::from_euler_degrees` applies fixed-axis X, then
Y, then Z rotations (`qz * qy * qx`).

`AttitudeTrack` consumes body-axis specific force and rates on a shared camera
clock, including available pre-roll. Its quaternion `Q(t)` maps body coordinates
into a world whose up direction is Z. Initial heading is defined as zero because
an accelerometer cannot determine a compass heading.

Initialization qualifies and averages a bounded interval of gravity
observations. When a transient precedes the first coherent interval, its gyro
rotation transports the estimate back to the start. Earlier acceleration cannot
pull the attitude away from that estimate. Integration uses actual intervals,
midpoint rates, and bounded substeps of at most 10 milliseconds and 0.1 radians.
Keeping intermediate poses preserves angular winding even if consecutive source
samples span a large rotation. Gravity correction accepts measurements only when
acceleration magnitude and the difference from predicted up pass their gates.
The default magnitude gate is within 0.15 g of 1 g; the default angle gate is 20
degrees. Rejected gravity observations leave gyro propagation active. Invalid
timestamps, excessive gaps, possible saturation, unqualified initial gravity,
and allocation limits fail explicitly. Pose lookup does not extrapolate outside
telemetry coverage.

Renderer and metadata preparation share mapped per-lens capture bounds and the
two-second limit on first-capture pre-roll used for gravity initialization. Both
reorder exposure clocks together with presentation timestamps when two physical
video tracks are reversed. Field 80 describes multi-track order. A packed
picture or the primary file of a split pair supplies just one presentation
table. Sharing that table between the two lenses preserves the assignment of
exposure records 4 and 12. A regression staggers the records by two milliseconds
and checks full and scoped preparation. Both paths require each chapter's first
capture center to follow the preceding chapter's last center for both lenses.
This check does not depend on complete IMU coverage. Capture bounds retain their
integer camera origin even when an adjacent telemetry sample is prepended on an
earlier sample origin.

A scoped renderer checks shutter coverage at the selected video frames and uses
the original chapter clock for gravity pre-roll. If the first shutter is
missing, it uses the same default gravity search across seeks. For decoder-clock
metadata, queries outside the video interval or shutter coverage fail, while
covered frames and source IMU remain available. A chapter boundary with a
missing capture endpoint starts an independent motion segment.

Metadata preparation additionally retains its default 250 ms initialization
search when first-capture pre-roll is shorter or absent. This preserves later
usable observations when initial frames precede telemetry or a brief startup
disturbance prevents their gravity qualification. Longer available pre-roll
allows initialization after startup disturbances beyond 250 ms, with unchanged
quality gates. Only the first independent segment uses this policy; later
segments separated by telemetry gaps use the ordinary initialization window. Any
camera may extend initialization within that same run, up to four seconds.
Rendering requires complete coverage of the selected interval.

Residual stationary gyro-bias estimation is optional and disabled by default. It
requires a strictly qualified still interval. Slow constant yaw and yaw bias are
indistinguishable using only gyro and accelerometer observations; a quiet signal
alone does not justify cancelling its yaw rate.

The target world orientation `T(t)` controls the output behavior:

| Mode            | Target                                                      |
| --------------- | ----------------------------------------------------------- |
| Off             | Raw attitude `Q(t)`                                         |
| Direction lock  | Level world orientation with fixed initial heading          |
| FlowState-style | Level world orientation retaining current unwrapped heading |

The last mode provides gravity leveling. It does not implement the vendor
implementation's proprietary heading planning, smoothing, motion classification,
or subject-aware behavior. Near a vertical body X axis, heading azimuth is
singular; the filter continues heading using the world-vertical gyro component.

## Camera timing and rolling shutter

The exposure clock, gyro clock, and decoded video PTS are distinct. In the
supported exposure-indexed recording, each decoded frame is matched with its
recorded exposure before timing corrections are applied. Mapping is validated
before reusing any decoder that ordinarily handles media-relative timestamps.
Pre-roll must be retained and all times rebased to the same nonnegative origin.

`InsvInspection::supports_realtime_clock` excludes explicit time maps, malformed
clock declarations, positive time-lapse intervals and group subtypes 2 (moving
time-lapse), 8 (static time-lapse) and 9 (TimeShift). Studio's
`LiveStabilization::IsTimelapse` at arm64 `0x141e6d4` and x86-64 `0x1607970`
groups all three for motion. These capture modes require a separate verified
mapper even when the interval is absent or zero. A positive eligibility result
still requires validation of the anchors, sample coverage and units.

The ordinary clock also excludes slow-motion subtype 17, non-unit time scale
(tag 73), variable-rate capture (215), and disagreement among original and final
frame-rate declarations (195 and 196). Compare positive rational rates by
integer cross multiplication so equivalent declarations agree. A malformed rate
or flag cannot authorize ordinary mapping. These exclusions are a conservative
reader policy. They do not infer a retiming curve from frame counts, nominal FPS
or the capture preset. Original packet timing and camera measurements remain
available for extraction.

For split recordings the SDK builds both lens clocks with one presentation
mapping. Studio's metadata descriptor identifies field 64 as `pts_type` and
fields 195 and 196 as the original and final frame rates. The SDK compares all
declared rates across both files, even if each file supplies only one rate.
Missing companion fields add no constraint. An explicit companion mapping must
agree with the primary path. Unknown (0) and MP4 (1) use decoder timing, while
exposure file (2) uses recorded exposures. Other values cannot establish the
shared clock. This check uses the existing companion summary and needs no extra
decoding. Generated split X5 tests exercise both lens orders, equivalent rates,
conflicts and ordinary pair decoding when motion is unavailable.

After qualification, rendering and photogrammetry decode the raw IMU record
against a common camera origin. The private decoder input contains the gyro
format, range and origin. The original recording keeps both presentation
mappings. The frame clocks apply the recorded exposure timing and gyro
adjustment once. A split X5 regression exercises Direction Lock and checks the
observation time when the exposure and video cadences differ.

### Selecting pictures

The reader retains native presentation ticks and the edit transform alongside
the microsecond exposure clock. Exact rational comparisons determine the
displayed pair, matching lens samples and cadence. Microsecond rounding cannot
decide which side of a trim contains a frame. The extra storage is linear in
sample count and selection uses binary searches. A video trim includes its start
and excludes its end. An inclusive point request selects the first pair at or
after the point. An exact saved identity must match both lenses in its chapter.
Exposure alignment uses the complete original tables before slicing to the
selected pictures.

Sparse frame selection uses the native sample tables on single-chapter inputs.
Sparse jumps require matching sample times and decoder origins. If those tables
cannot be read, ordinary frame export keeps decoding sequentially. Chapter
sequences preserve their continuous heading and sequential decoding. Transformed
tracks cannot supply an unambiguous sensor scan direction. For separate files
the renderer requires an identity display matrix on both lenses to apply a
shared readout. The companion check uses the track header already visited at
inspection. It leaves primary-only observations and raw decoding independent.
Auto may omit an unavailable readout with a warning. Corrupt timing can
disqualify Auto independently of global motion with readout Off.

### Aligning exposure-indexed recordings

File stabilization, per-frame motion metadata and archive timestamps share the
same exposure-clock reader. Each full-resolution channel starts with a signed
lower bound of `i64::MIN`. It accepts only timestamps strictly greater than the
bound and advances the bound with each accepted sample. This matters when a
clock regresses for several consecutive rows. Shutter values, record lengths and
clock units still require validation. The renderer reports dropped counts by
record. The public telemetry decoder remains strict, and the archive retains the
source bytes and every original row. Gyro discontinuities continue to use the
separate motion coverage rules.

The nearest exposure to the first-frame camera timestamp supplies the base
index. Studio's `NearestIndexToExposureTimeOffset` selects the later observation
when the distances are equal. For exposure-file PTS mapping,
`SystemTimestampMsFromVideoPts` adds the first segment's trim count to that base
index. A base of five and a trim of two select exposure seven. The full
presentation table must fit from this index before any seek or range selection.
The two physical channels are aligned before any lens reversal. When both lenses
share record 4, both use its trim count.

Only record 61 supplies trim offsets. Its 28-byte `TEO1` header is required.
Record 57 is panorama rotation and never affects the exposure clock.
Little-endian version 1 at byte 4 precedes the presence mask at byte 6. Signed
32-bit frame counts at bytes 8 and 12 apply to exposure records 4 and 12 when
mask bits 0 and 1 are set. Missing and negative values contribute zero. The next
two fields belong to proxy records 52 and 54, which do not supply original-frame
timing.

The SDK declines to map ambiguous, short, unsupported or out-of-coverage `TEO1`
data. Archive extraction retains the source records with a warning.
Decoder-based clocks keep their existing first-frame and PTS calculation.
Timelapse and edited time maps still require separate timing support.

Generated V3 trailers exercise both IDs, mask and signature checks, repeated and
regressing timestamps, pre-roll, track reversal and coverage failures. A
generated two-track video checks the reconstructed archive timeline and
byte-identical tail. The X4 and X5 recordings share one exposure table between
lenses. X4 Air and X6 exercise separate exposure clocks. None of the four
recordings contains a trim offset block.

### Exposure center and sensor readout

For a recorded camera exposure timestamp `E`, recorded gyro/video adjustment
`delta`, and shutter duration `S`, the vendor timing conversion establishes the
exposure center:

```text
t_center = E + delta - S/2
```

All terms above must first use the same unit. X5 raw timestamps use
microseconds; the recorded adjustment is milliseconds and the exposure duration
is seconds. Corrections must be applied once. The two lenses can have distinct
exposure observations and therefore distinct capture times.

Standalone raw normalization can omit lens offsets using the defaults described
above. Rendering requires the recorded source lens. `readout_profile` checks the
supplied camera, raw gyro flag, sensor convention and readout value against the
prepared profile. A conflicting or malformed readout field cannot supply a
sweep. Exposure observations remain independently accessible.

X5 metadata tag 25 is a recorded-resolution readout duration in milliseconds,
converted to seconds by `X5MotionProfile::rolling_readout_seconds`. It is not a
guessed fraction of the nominal frame interval. The verified unrotated profile
scans top to bottom in each decoded fisheye. A source fraction `f` has time:

```text
t_capture(f) = t_center + readout_seconds * (f - 0.5)
f = (source_y + 0.5)/decoded_height
```

The fraction comes from the projected source pixel, not the output panorama row.
The automatic profile uses `[0,1]` over the recorded active image. This duration
scope is an implementation inference supported by two independent paths: the
vendor implementation calls the value resolution-specific and samples it across
normalized source texture v; the primary telemetry-parser X5 path forwards tag
25 unchanged and explicitly ignores source crop dimensions. Applying an
additional firmware `destination/source` ratio would shorten the sweep without
support from either path. Physical scan timing has not been independently
measured, and this is not a claim of exact vendor parity.

The profile still validates the spatial crop metadata. Crop offsets are relative
to the center of the source sensor:

```text
crop_start = (source_height - destination_height)/2 + y_offset
crop_end = crop_start + destination_height
```

The profile validates both crop axes and permits signed offsets only when the
complete crop remains inside the sensor. A standalone profile needs explicit
zero rotation. A file-backed profile can use the native identity transforms when
the rotation tag is absent. Malformed, ambiguous or out-of-bounds
transformations fail. Pure image scaling preserves normalized readout fractions.
Additional image rotations or crops applied after capture require an explicit
readout transform.

`ReadoutPoseTable` describes a general source sensor, with four scan directions,
an increasing crop interval within the supplied readout domain, and bounded
uniformly spaced poses. For example, a caller removing the top and bottom 10
percent of an already captured image supplies `[0.1,0.9]`; this is separate from
the firmware crop already represented by the recorded-resolution duration.
Entries are rotations `Q(t_capture).inverse() * Q(t_reference)`. The global
sampling rotation is `Q(t_reference).inverse() * T(t_frame)`, so the combined
source lookup is `Q(t_capture).inverse() * T(t_frame)`. A lens must choose its
capture time from its own projected source position. The table resolves angular
winding before shortest-arc interpolation and supports the same representation
on CPU and GPU.

## Recording chapter continuity

Sequence video export continues the existing world pose and unwrapped heading on
the recorded camera clock. It validates repeated sensor measurements at
overlapping chapter tails and rejects clock resets or coverage gaps. Each lens's
first exposure center must be later than its preceding chapter's last exposure
center on the recorded camera clock, including after track-order reversal.
Identical overlapping gyro measurements do not establish continuity when frame
capture timestamps restart; retained gyro windows with advancing frame captures
remain supported. Gravity initialization and Direction Lock are retained across
the recording; a trim starting in a later chapter prepares the preceding motion
first. Only adjacent chapters' bounded telemetry is retained during preparation.
See [sequence stitching](sequence-stitching.md) for the processing and audio
contract.

## Recorded factory calibration

The observed tag-31 `gyro_calib` payload has six little-endian `f64` values
followed by a little-endian `u64` timestamp, totaling 56 bytes.
`RecordedImuCalibration` retains that shape and checks finite values and
conflicting declarations. It does not assign an undocumented bias order, unit,
or subtraction sign. Unsupported layouts fail explicitly.

For the shared X5 recording the six values are approximately
`[-0.004882813, -0.000976563, 0.015625, -0.004261058, -0.013848438, 0.002130529]`,
and the final timestamp is zero. Neither the public vendor header nor the
inspected primary telemetry parser establishes enough semantics to subtract
these values. Optional stationary residual estimation remains separate.

## Evidence and verification

The static vendor evidence below refers to the arm64 iOS 1.10.4 `INSCoreMedia`
framework. Its SHA-256 is
`3b905b46e46053d9c426c4af8bb28e449666d3ddf1c03419ab564ed2b0a01409`. These
addresses were read with `nm` and `llvm-objdump`; no vendor binary was run.

| Fact                                                                                    | Static source                                                                                                                                                                                     |
| --------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| X5 internal family A3 has Objective-C gyro type 33                                      | `Headers/INSExtraGyroData.h`; camera registry identifies X5/A3                                                                                                                                    |
| A3 maps to stabilizer gyro type 145                                                     | `+[INSGyroPlayer(stabilizer) dataTypeToStabilizerGyroType:]` at `0x1f3220`, table at `0x50720ec`                                                                                                  |
| X5 lens IDs 113, 115, 117, 118 select that gyro family for dual-lens use                | `bac::BaseUtil::GetLensConfig` at `0x172c410`, X5 branch `0x172c5e8`                                                                                                                              |
| Raw rate becomes intermediate gyrostab `(-y,z,-x)`; vendor gravity becomes `(y,-z,x)`   | `ins::AlignAxes` gyro type 145 branch at `0x19fc288`                                                                                                                                              |
| Gyrostab coordinates are Z-up; the vendor implementation's GL conversion is `(-y,z,-x)` | `ins::FromHorizonalRotation` uses down `(0,0,-1)`; `bac::BaseUtil::QuatFromGyrostablib` at `0x172dcb8` conjugates by `(w,x,y,z)=(.5,-.5,.5,.5)`; inverse constants at `0x5158640`/`0x5158650`     |
| Raw acceleration uses g and has no implicit sign flip during scaling                    | `StardardWithRawAcc` at `0x657dd4`                                                                                                                                                                |
| Vertical sweep is the default                                                           | `Headers/INSRender.h:232`; `INSSphericalPanoObject` constructor writes true at `0x6dee8..0x6def0`, matching the setter ivar at `0x70b94`                                                          |
| Vertical sweep uses projected source v for each lens                                    | `INSSphereModel` at `0x64b35c` and `0x64b5ac`; `calLensTexture:point:u:v:` normalizes native y by source height at `0x64d2c0..0x64d308`                                                           |
| Readout is centered on frame time and increases with source v                           | `INSSphericalPanoObject::applyGyroStabilization:` at `0x6f27c..0x6f284` and `0x6f2d0..0x6f2e8`                                                                                                    |
| Crop origin is centered plus recorded offset                                            | `INSOffsetCalculator::cropOffset` negates metadata offsets at `0x3cce1c`; `OffsetConvert::convertOffset` forms half the dimension difference minus that supplied offset at `0x1e38f54..0x1e38f70` |
| Exposure center subtracts half shutter duration after the clock adjustment              | `arvrender::GyroTimeConverter::StaticAddDeltaTime` at `0x43fa9b0`                                                                                                                                 |
| Tag-25 sweep duration is milliseconds                                                   | Vendor sample `CameraConfigByJsonController.swift` carries `rollingShutterTime` through `rollShuuterTimeMs` to sweep time; `Headers/INSGyroPlayer.h:32` also specifies milliseconds               |

Independent primary sources corroborate the data units and format:
[telemetry-parser's INSV reader](https://github.com/AdrianEddy/telemetry-parser/blob/master/src/insta360/record.rs)
labels acceleration as g and exposes tag 25 as frame readout time;
[its metadata parser](https://github.com/AdrianEddy/telemetry-parser/blob/master/src/insta360/extra_info.rs)
decodes the six unnamed calibration values and final timestamp.
[Gyroflow's frame transform](https://github.com/gyroflow/gyroflow/blob/master/src/core/stabilization/frame_transform.rs)
uses source coordinates and a centered time interval. Its generic sensor crop
scaling depends on additional per-frame lens parameters that the Insta360 parser
does not emit; it does not apply the X5 firmware crop ratio again. Its
normalized IMU API changes units and coordinate conventions; its output must not
be mixed directly with this crate's raw decoded samples.

The shared X5 recording reports 32 g and 2000 degrees/second IMU ranges, 21.244
milliseconds of readout, zero file rotation, and a centered 5376-square to
5312-square crop. That crop has physical origin 32 pixels, while the recorded
readout duration spans the decoded active image with interval `[0,1]`. Its
earliest gyro sample precedes the first video timestamp by about 0.764 seconds.
Both lenses share primary exposure row 23 for frame zero. Tests compare the
first, middle and final frame centers against independently read exposure
timestamps, then seek backwards and recheck the last correction.

Focused tests cover all three axis basis vectors, angular integration
covariance, specific-force sign, unit preservation, malformed and opaque factory
calibration, centered and shifted crop coordinates, source pixel centers,
readout units, and explicit rejection of unestablished profiles. Fusion and
renderer tests additionally exercise tilted starts, rotating trajectories,
acceleration disturbances, heading wrap, telemetry gaps, and CPU/GPU source
readout agreement.

This implementation corrects orientation. It does not reconstruct translation,
depth, six-degree-of-freedom camera motion, exposure blur, or lens parallax.
Gravity cannot prevent heading drift or reliably distinguish every sustained
linear acceleration from tilt. Validation on a single real X5 recording does not
establish behavior for every firmware version, capture mode, housing, or
transformed image pipeline.
