# Studio dual V6 CPU projection

The SDK can project a unit sphere direction with supplied Studio poses. This
isolates lens geometry and readout correction so each can be checked against the
supplied macOS worker without a camera or recording. It covers one native lens
slot at a time, in normalized canvas coordinates with an unflipped horizontal
axis and zero output offset.

## Using the projection stage

- `motion::studio::project_v6` takes a V6 `ParsedLens`, resolved field of view,
  native lens index, pose, target and direction. It computes one projection.
- `motion::studio::StudioV6Readout::new` takes the same lens, geometry, index,
  initial pose and target plus a borrowed table of 51 orientations and a
  vertical scan flag. Prepare this once per exposure and lens. Its `project`
  method accepts a direction and performs the CPU readout correction without
  allocation. The caller supplies the pose order. The scan flag selects the
  projected row when set and the column otherwise.
- Both paths return normalized binary32 UV coordinates for a visible ray, `None`
  for angular clipping and an error for invalid inputs. A valid UV can lie
  outside the canvas. The flow map keeps these coordinates.

The three raw offset angles and native slot determine the Studio mounting
rotation (`Ry(b + 90°) Rz(a) Rx(c)`, with slot 0 post-multiplied by `Rz(180°)`).
The general stitcher's stored lens orientation matches this mount up to a fixed
right-multiplied `Ry(180°)` body-frame half-turn for both lens slots
(`calibration_orientation = studio_mount * Ry(180°)`): slot 0 (first parsed
record) stores `Ry(b + 90°) Rz(a) Rx(c) Rx(180°)` and slot 1 (second parsed
record) post-multiplies that product by `Rz(180°)` (equivalent to
`Ry(b + 90°) Rz(a) Rx(c) Ry(180°)`).

## Observed ARM64 operations

The [generator](../scripts/reference/studio_projection.py) shares the
[worker identity and interpreter](studio-reference.md) with the motion
references. REA Mach-O function-start evidence prefixes are `ev_f9dfc200`,
`ev_d02843e0` and `ev_e7f488bb`. Addresses below refer to the verified ARM64
slice.

1. OffsetParser at `0x2b7f1f4` receives decoded angles `a, b, c` and constructs
   `Ry(b + 90°) Rz(a) Rx(c)`. MultiFlowstateSystem initialization at `0x150bfe8`
   converts the matrix back to a quaternion through `0x33cf90`. Slot zero
   postmultiplies by a half-turn about Z. The matrix round trip can affect exact
   optical-axis hits.
2. The initial flow rotation at `0x1500c30` and the readout rotation at
   `0x1507c90` both multiply `mount × pose × target`. The generator compares
   these results bit for bit with an identical input pose.
3. The panorama callback at `0x1511990` constructs and rotates the sphere
   direction. The projection wrapper at `0x2b91c38` enters OmniProjection with
   RadtanDistortPro at `0x2b92030`. It handles either exact optical pole before
   clipping. Elsewhere it compares the normalized Z component with
   `cos(full_fov / 2) - 0.01`. Fused products affect this comparison at the
   boundary. Projection uses the reciprocal of `xi × norm + z`, the 13
   distortion coefficients and the lens intrinsics.
4. The normalized path at `0x1501264` and FlowMapCpu at `0x1501450` supply unit
   lookup scales and pixel dimensions for convergence. The worker at `0x1507a48`
   multiplies the selected UV component by 50. It clamps outside the table and
   uses shortest-arc SLERP between neighboring poses. Nearly collinear poses use
   linear weights without final normalization.
5. The worker rejects an invalid initial projection. It then refines up to four
   times, stopping when the two-dimensional displacement falls below four
   pixels. A rejected intermediate projection contributes the scaled sentinel
   `(-1 / width, -1 / height)`. The worker always samples and projects once more
   after the loop, checks the final validity flag and stores binary32
   coordinates or `(-1, -1)`.

## Reproducing the evidence

On Apple Silicon macOS, from the SDK checkout with the pinned worker path in
`STUDIO_WORKER` and the inline dependencies cached, run

```sh
uv run --offline --no-project scripts/reference/studio_projection.py "$STUDIO_WORKER" |
  cmp - tests/studio_projection/cases.json
```

The generator checks and rebases the two original dispatch slots, calls Darwin
math on scalar inputs and runs the complete single-cell CPU worker under bounded
emulation. The [vectors](../tests/studio_projection/cases.json) use controlled
poses, canvas sizes, intrinsics, field of view and distortion. The
[Rust comparison](../tests/studio_projection/check.rs) checks 128 directions
both before and after readout, including 48 held-out directions and 16
additional endpoint cases. Both scan axes reach every observed refinement count
from zero to four. Three additional directions at adjacent binary64 depths
isolate the angular cutoff. The comparison checks the mount, initial rotation,
rotated ray, binary64 coordinates and actual refinement count for each case,
along with exact binary32 coordinates and visibility decisions.

These observations cover the normalized CPU path. They leave camera-specific
scan selection, raw gyro filtering, choice of stabilization target and
registration to the recorded images outside the projection stage. No
camera-specific mode, including X4 Air, is qualified by these vectors alone.
