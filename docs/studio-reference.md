# Studio motion references

The SDK compares its motion profile selection against
[reference vectors](../tests/studio_reference/motion.json) generated from the
supplied macOS Studio worker. The generator emulates selected ARM64 machine
instructions in isolated memory. Customers need neither Studio nor an emulator.
The checked-in JSON contains numerical results and provenance only.

## Reproduce the observations

From the SDK checkout, set `STUDIO_WORKER` to the universal
`Frameworks/libstudio_worker.dylib` in the matching Studio installation. Run the
following with the inline Python dependencies cached for offline use.

```sh
uv run --offline --no-project scripts/reference/studio_motion.py "$STUDIO_WORKER" |
  cmp - tests/studio_reference/motion.json
```

The [generator](../scripts/reference/studio_motion.py) verifies SHA-256 of the
universal binary and its ARM64 slice before mapping any pages. It exposes only
selected read-only image pages and writable input memory. An unexpected call
outside the mapped pages, unexpected stop or instruction budget exhaustion fails
generation. A changed worker requires a new analysis of its entry points,
metadata and object layouts. Keep the old vectors for comparison during that
analysis.

## Lens and inertial data

The generator exercises all 256 possible version bytes against every registered
camera and lens pair. It starts after conversion of the trailing offset token,
extracts the byte at `0x2fe89b0`, and invokes `GetLensConfig` at `0x14e90c4`. A
success entry records the returned gyro type. A diagnostic entry counts branches
to the observed diagnostic blocks and stops before logging. Rows with one result
for every input store `all_versions_gyro_type`. These synthetic arguments test
dispatch independent of which offset generations shipped.

| Camera            | Observed gyro types by version byte                                                    |
| ----------------- | -------------------------------------------------------------------------------------- |
| ONE               | 0 for every version                                                                    |
| ONE R and ONE RS  | 17 for every version, except ONE RS lens 62 uses 36                                    |
| ONE X             | 16 for every version                                                                   |
| ONE X2            | 0 selects 28, 1 and 12 select 26                                                       |
| X3 and X4         | 0 selects 147, 1, 4 and 11 select 145, 12 selects 152                                  |
| X4 Air, X5 and X6 | 0 selects 147, 1 and 4 select 145. X5 lens 114 reaches a diagnostic for every version. |

`AlignAxes` at `0x2b948fc` transforms both three-component vectors for each
observed type. Unit vectors and a mixed signed input test component order and
polarity. The SDK consumes specific force, opposite in sign to Studio's downward
gravity. The type 145 comparison uses the camera-to-projector mounting
independently established for [qualified recordings](stabilization.md). Matching
a selector or intermediate vector alone cannot qualify another camera, including
X4 Air.

## Filtering and time

- `ResolveFilterType` at `0x14eb104` uses the original VideoAsset virtual
  methods for the supplied camera pointer without extra metadata. ONE X reaches
  an additional asset-path predicate and is excluded from this filter
  experiment. A separate block starts after the subtype lookup at `0x13d93a8`
  and applies the final selection at `0x14eb27c` to the Air default. Subtype 8
  selects 6.
- `inputGyroDataBatch` at `0x2ba346c` receives explicit sample timestamps,
  previous interval and requested filter. The interpreter stops on entry to the
  selected filter, or records the validation return code. Short nonempty batches
  select 6 and require a positive previous interval. This experiment covers
  dispatch only.
- `PrecomputeStabilization` at `0x1425254` receives already-decoded delay and
  sweep values in milliseconds with the special camera predicate inactive. Zero
  sweep bypasses this assignment and the fixture records null. Filter 6
  subtracts one millisecond before narrowing to binary32. The converter blocks
  at `0x14cb77c` and `0x14cb7fc` begin after shutter lookup and must produce
  identical binary64 centers given exposure and delay in milliseconds and
  shutter duration in seconds. These blocks do not determine which exposure
  record a file uses.

## Evidence boundaries

REA Mach-O function-start records for this worker have identifiers prefixed
`ev_24245943` (lens and filter), `ev_ad01fb03` (axes), `ev_f3b14f89` (batch) and
`ev_1d4cb0ec` (time). Ghidra's ARM64 and Hopper's x86-64 views independently
confirm the Air selector and axis branches. The Intel slice SHA-256 is
`1f9caf56c0e9cdc233625e4e8a5be7fb38e8ea0134aba1810e6a2e81f9a28029`. The supplied
Linux MediaSDK library SHA-256 is
`5a76cf19e955313044af41e9b37389f7f22b469aebcc2829e6ce9a165fd6d959`. Its selector
at `0x618bda0` and axis routine at `0x62c3bf0` corroborate the Air 145 and 147
distinction. macOS supplies the numerical expectations.

The isolated observations leave full asset parsing, filter state, final lens
projection and physical sensor behavior outside their coverage. A complete
Studio rendering comparison requires independent final poses and pixel
references for the same recording and settings.

## Jitter, FIR and box gravity

The Rust gravity corrections validate the input track before updating any
orientation. They require finite, strictly increasing timestamps, finite gravity
and valid unit quaternions. This prevents malformed rotations from producing
nonfinite samples during normalization.

The [filter generator](../scripts/reference/studio_filters.py) uses the same
hash-checked worker on Apple Silicon. It additionally emulates a bounded heap
and stack, resolves the observed memory imports in guest memory, and uses Darwin
math for sine, cosine and power. It never passes guest addresses to host
libraries. From the SDK checkout, compare the complete generated file.

```sh
uv run --offline --no-project scripts/reference/studio_filters.py "$STUDIO_WORKER" |
  cmp - tests/studio_reference/filters.json
```

- The generator constructs `JitterFilter` at `0x2be51f8` and `GyroFilterFIR` at
  `0x2bbadb4`. It invokes the original methods at `0x2be5218` and `0x2bdb018` on
  synthetic nine-channel samples with distinct timestamps. The first two inputs
  produce no output. Jitter replacement averages the outer vectors when the
  middle rate's dot product of deviations from its neighbors exceeds 1250. The
  middle timestamp survives. The optional FIR uses the suffix of the
  constructor's thirteen taps during warmup and the middle timestamp of its
  current window. The batch caller can change the taps, disable the FIR or
  handle the first output separately.
- The orientation reference starts at `0x2ba6e18` after the two setup calls,
  with a fresh jitter object, gyro type 145, raw axes, FIR off, no timestamp
  selection and output stride one. It replays the original batch loop through
  `0x2ba759c` and records the entire timestamp ring, quaternion ring and
  cumulative rotated gravity. The first emitted sample retains its timestamp and
  identity quaternion. Subsequent outputs use the adjacent timestamp midpoint
  plus 0.001 seconds. Each increment integrates the two rates using the actual
  elapsed time and normalizes the quaternion product. For increments above the
  small-angle threshold the SDK evaluates the half-angle with Rust
  `libm::sincos`. This keeps platform math library rounding out of the running
  orientation and cumulative gravity sums. Each track must match its original
  binary64 reference hash on every platform.
- Bias-enabled references invoke the constructor at `0x2bc3af0` with the 501 and
  50 arguments from `0x2ba19f4`. The estimator at `0x2bc3b74` sees up to 2,000
  aligned raw samples before the integration pass continues the same state. It
  accepts a new mean only if every absolute rate mean is below 0.03 and every
  mean square of the lagged differences is below 0.000005. Disabling bias skips
  both calls. Neither selection is a camera default.
- For short batches the generator continues through `0x2ba7be4`. The worker
  derives one correction from normalized mean gravity and updates the whole
  quaternion ring. The SDK rejects the antiparallel SVD branch at `0x2ba7630`
  and degenerate inputs. The implementation stores one result per retained row
  and bounds the estimator to its two rolling windows. All four output arrays
  have independent hashes, including cases crossing 2,000 inputs.
- The long-window reference enters `inputGyroDataBatchWithBoxGravityFilter` at
  `0x2ba759c` with cumulative, rotated gravity already prepared. It follows the
  ten-second constructor window with low-pass filtering enabled. A branch to
  `0x2ba75d0` selects separate short-recording processing. The ten seconds
  govern averaging and give no evidence for a gravity initialization timeout.
- For long inputs Studio differences symmetric cumulative endpoints, divides and
  normalizes in binary32, replicates edge vectors and widens to binary64. It
  calls `getButterCoeff` at `0x2c22b28` with order two and 0.02 Hz, then the
  three-channel `filtFilt` at `0x2c24f14`. The generator records the
  denominator, numerator and initial state and stops at `0x2ba7b9c` after both
  passes. Six odd-reflected samples at either edge initialize the passes. The
  steady-state calculation retains the worker's pivot and fused matrix product.
  Ghidra on ARM64 and Hopper on Intel independently identified the calls and
  data layouts. The ARM64 slice supplies the expected values.

The [fixtures](../tests/studio_reference/filters.json) separate development and
held-out gravity signals. Tests compare coefficient and initial-state binary64
bits and SHA-256 of **every** input and output row in little-endian binary64
order. The synthetic rates exercise boundaries, including a case sensitive to
fused arithmetic. They make no claim about a shipped camera rate. These tests
cover only the specified filter stages. Recording-specific preprocessing,
quaternion smoothing, final projection and rendered pixels require separate
evidence.

## Selecting the source offset

Run the same reproduction command with `studio_offsets.py` and
[the offset vectors](../tests/studio_reference/offsets.json). The generator
reads the named ExtraMetadata field-number constants, exercises the two-lens V1
packed word, and probes the getter predicates on their boolean input boundaries.
These are isolated instruction blocks. The observations apply to the decoded
metadata container and the AssetInfo values passed to the gyro resolver. They do
not reproduce how every file populates those objects.

For the two-lens V1 path, the packed final word's upper 16 bits must be zero.
The branch at `0x2fe4668` processes two lenses. Both lens identifiers come from
the low eight bits at `0x2fe46c8`. The lens version comes from shifting by eight
at `0x2fe4e48`. For example, 387 gives lens 131 and version 1. The reference
also covers X4 and X5 values 1095 and 1137. In a V6 source the lens IDs reside
in separate records instead.

The SetupItems callbacks at `0x1535560`, `0x15423b0` and `0x154285c` skip empty
offset strings for keys 5, 111 and 197. The AF callback at `0x155e1b0` can
select a default protobuf object when invoked without an AF submessage. An
absent wire field alone cannot establish the values in the internal buffer.

1. The VideoAsset path delegates to ExtraInfoAsset when present. Its primary
   `GetOffset` looks for current offset 5 and queries 111 only if that key is
   absent. The selected value passes through `OffsetUtil::IsValid`. Failure
   leaves an empty primary value. VideoAsset can refresh the primary from its
   own current offset.
2. In the observed GetAssetInfo paths, a presence check on current V6 key 111
   precedes the secondary `GetOffsetV6` lookup. Inside that getter, key 197 can
   trigger AF generation. The internal AF lens-info buffer (metadata key 177)
   must supply two nonnegative little-endian 32-bit values. The call at
   `0x13d0964` passes the second value before the first. Generation must succeed
   and produce a valid offset. Failed AF preparation leads back to the stored V6
   path, which checks validity and excludes defaults. The internal buffer layout
   does not describe the protobuf wire encoding.
3. `ResolveGyroType` at `0x14ea8d8` selects the nonempty primary before the
   secondary. The vectors cover empty and absent values and both inline and
   heap-backed strings. An empty secondary provides no usable offset. This
   selector does not retry after a failed lens lookup. The observed fields are
   separate from original offsets, accessory conversions and user-selected
   output geometry.

REA records prefixed `ev_968c2370`, `ev_f7bf6400`, `ev_bb78e3ad` and
`ev_8762356f` identify the ExtraInfoAsset, VideoAsset, offset resolution and
gyro resolver boundaries respectively. This evidence establishes neither AF
conversion equivalence nor a projector transform for an unqualified lens.

## Readout grid and cached pose lookup

The [timing tests](../tests/studio_timing.rs) replay the batch decision,
exposure centers and each of the 51 query times per sweep. Filter 6 subtracts
one millisecond from the resolved delay before conversion to binary32. The
center adds the camera epoch after a fused multiply-add of the shutter and
delay. The ARM64 flow map unrolls the grid at `0x1500cfc`. Multiplying the index
by 0.02 before the fused operation preserves the worker's binary64 rounding. The
caller must provide the selected filter, shutter and readout duration.

`StudioPoseTrack` borrows an ordered cache of already smoothed orientations.
Ghidra located the ARM64 lookup at `0x2bad060` and Hopper identified the Intel
counterpart at `0x31f2f80`. The probe starts after locking and stops before
unlocking. It evaluates the two imported math functions with the host math
library. Wrapped buffers, opposite quaternion signs, interior and endpoint
queries exercise the interpolation and normalization paths. Cache validation is
linear, then each query does a binary search without allocating.

Pose lookup tests compare quaternion components bit for bit on Apple Silicon
macOS. Other platforms allow an absolute difference of 16 binary64 epsilons per
component during SLERP to account for rounding in trigonometric functions.
Direct copies of the last or only pose, query statuses, timestamps and the
hashes of the underlying tracks remain exact.

Reproduce both comparisons on the reference macOS host.

```sh
uv run --offline --no-project scripts/reference/studio_readout.py "$STUDIO_WORKER" |
  cmp - tests/studio_reference/readout.json
uv run --offline --no-project scripts/reference/studio_poses.py "$STUDIO_WORKER" |
  cmp - tests/studio_reference/poses.json
```

The pose probe also executes four fresh filter 10 batches for each of the nine
resolved gyro types, including both X4 Air conventions. After each gravity
correction it leaves the timestamp and quaternion rings at offsets `0xc0` and
`0x98` untouched. It queries the worker on that same object at ten times
including both endpoints and queries outside coverage. The
[filter test](../tests/studio_filters.rs) checks every intermediate digest and
all 360 final outputs, including the worker's status codes. These cases exercise
both short and long inputs, bias on and off, and a held-out signal. The SDK's
`StudioPoseTrack::from_box_gyro` exposes this specific chain. It requires a
fresh complete input, explicit bias policy, stride one and FIR off. `lookup`
returns the rotation and status. The last pose and a singleton have distinct
status values even when the requested time equals the endpoint.

The [V6 projection comparison](studio-projection.md) consumes supplied
rotations. None of these checks establishes how Studio produces the complete
smoothed path, chooses the reference heading, or carries filter state across
recording chapters. The SDK keeps both Studio rendering modes unavailable.

## Filter 10 long-batch orientation correction

`correct_box_gravity` accepts the complete output of `integrate_box_gyro` and
the original batch's mean interval in seconds. For the constructor's ten-second
window, the long branch begins at a retained row count of `10 / interval + 3`.
The SDK reads cumulative sums directly from the track, uses one temporary array
for both filter passes and overwrites the quaternions in place. Timestamps and
cumulative gravity are unchanged.

The [filter generator](../scripts/reference/studio_filters.py) now also executes
the ordinary batch dispatcher at `0x2ba346c` and the filter 10 prologue. It
checks the three options passed to `0x2ba6d40` and the mean interval. The two
setup calls are outside the replay. The generator supplies a fresh jitter
object, optional bias estimator, full-rate rings and no FIR. It resumes at
`0x2ba6e18`, captures the integrated ring, then continues through the actual
low-pass filter and correction loop. The long cases record a hash of the
binary64 filter output at `0x2ba7b9c` and a separate hash of every corrected
quaternion at `0x2ba8410`. The generator also checks the cleanup return code.

- Studio narrows the filtered vectors to binary32 before applying a correction.
  The file dispatcher sets `W4` to zero at `0x2ba3550`. When every cumulative
  gravity norm is at least 0.01, the loop at `0x2ba7fbc` rotates each negated
  vector by the accumulated tilt. It normalizes the incremental tilt product and
  right-multiplies each stored orientation by its conjugate. The final product
  goes directly into the ring without another normalization.
- A single cumulative norm below 0.01 instead selects `0x2ba81bc`. Studio
  derives a heading from the first filtered gravity direction and an up axis
  from the mean of the filtered vectors. It constructs one basis for the batch,
  converts it to a quaternion and normalizes each corrected product. The SDK
  rejects degenerate bases and the antiparallel SVD case when the heading is
  required. The ordinary incremental path does not consume that heading.

The [orientation tests](../tests/studio_filters.rs) compare exact little-endian
hashes through both paths. Synthetic inputs cover the long-batch boundary, bias
estimation, a held-out three-axis rotation, vertical and inverted gravity, and
zero and nonzero first vectors below the norm threshold. These observations
apply to the ordinary file dispatcher with the supplied options. They do not
establish the other dispatcher's `W4 = 1` behavior, per-recording option
selection, downstream smoothing or rendered-image equivalence.
