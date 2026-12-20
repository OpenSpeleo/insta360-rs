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

Each of the two offset records supplies its own three angles. The native slot is
the record's position in the offset. Studio constructs `Ry(b + 90°) Rz(a) Rx(c)`
from that record and postmultiplies by `Rz(180°)` only for slot zero. The SDK
converts from the general stitcher's body frame to Studio directions with
`Ry(180°)`. For both slots the stored orientation is `studio_mount × Ry(180°)`.
For example, body +Y and +Z correspond to Studio +Y and −Z before applying the
mount.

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
isolate the angular cutoff. On Apple Silicon macOS the mount, initial rotation
and rotated ray must match exactly. Other math libraries can round sine and
cosine differently, so those unit-vector and quaternion components allow an
absolute error of 16 binary64 epsilons elsewhere.

Projecting each recorded ray must reproduce its exact binary64 coordinates and
visibility on every platform. The end-to-end checks require exact binary32
coordinates, visibility and refinement counts. One reference ray hits the rear
optical pole exactly. If rounding moves the computed ray off that pole, both
public paths must clip it before any refinement.

These observations cover the normalized CPU path. They leave camera-specific
scan selection, raw gyro filtering, choice of stabilization target and
registration to the recorded images outside the projection stage. No
camera-specific mode, including X4 Air, is qualified by these vectors alone.

## Independent comparison with Studio 6.0.6

The [comparison script](../scripts/reference/studio_projection_606.py) checks
the SHA-256 of the 6.0.6 universal worker and ARM64 slice separately. It uses
the same bounded interpreter and reads the existing vectors without changing
them. On Apple Silicon with the inline dependencies cached, run

```sh
uv run --offline --no-project --python 3.12 scripts/reference/studio_projection_606.py \
  "/Applications/Insta360 Studio.app/Contents/Frameworks/libstudio_worker.dylib"
```

The comparison starts after tokenization at `0x2e86098` in OffsetParser
(`0x2e85d4c`). It supplies two records with different angles, calls Darwin's
numeric conversions and trigonometry, and runs the mount conversion in
MultiFlowstateSystem initialization at `0x1819904`. All 16 reference mounts
match bit for bit in each of V1, V2, V3 and V6. The script also prints the four
rotated rays for the [asymmetric calibration test](../tests/calibration.rs)
using identity pose and target.

For V6, the initial flow rotation at `0x180f424`, panorama callback at
`0x181f2ac` and projection at `0x2e9a3ec` match the stored initial rotations,
128 sphere directions and rotated rays, 128 visibility decisions and all 90
visible UV pairs. The test uses the generator's controlled projection inputs. It
stops before readout correction and makes no projection claim for V1, V2 or V3.
REA function-start evidence prefixes in the same stage order are `ev_d569397a`,
`ev_a54d6e42`, `ev_188dbd4f`, `ev_fcd6a1f3` and `ev_63f85118`.

### Recorded offsets

A separate Apple Silicon comparison used both current and original offsets from
the [four recordings](../tests/fixtures/recordings/README.md). For each offset,
resolve just that record with its recorded camera name and source, before any
accessory conversion. Feed the same tokens to OffsetParser. To compare the
resolved SDK quaternion `(w, x, y, z)` with the worker's native XYZW order, use
`(z, -w, -x, y)` to undo the body conversion.

With the pinned Rust compiler in release mode, all 52 slot comparisons matched
bit for bit. X4, X4 Air and X5 each supplied all four layouts, and X6 supplied
V6. Exact agreement depends on the math library and compiler optimizations. For
X6 slot zero (`0.129, -0.118, 89.675` degrees), the debug build called sine and
cosine separately. The sine of the Y half-angle differed from Darwin's combined
`__sincos_stret` by one unit in the last place. The largest absolute quaternion
component difference was 3.33 × 10⁻¹⁶.
