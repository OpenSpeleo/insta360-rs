# Housings and underwater correction

The [generated catalog](housing-catalog.md) records the camera/housing table,
optical IDs, native curves, source masks and evidence paths. Its source is the
Rust registry, not a separately maintained documentation table. Paths identify
the SDK distribution or application bundle and contain no workstation paths.
Official SDK/app constants are used as specifications; synthetic validation and
real-recording qualification are reported separately.

## Selection and overrides

`StitchConfig.optics` holds an `OpticalConfig` in Rust and Python. Its
`housing`, `environment`, `lens_accessory` and `mounting_accessory` each default
to `Auto`. A housing can be used in air or underwater, so selecting one leaves
the medium and accessories under independent control.

Housing values are `Auto`, `None`, `VentureCase`, `DiveCase`,
`SphericalDiveCase`, `InvisibleDiveCase` and `DiveCasePro`. Environment is
`Auto`, `Air` or `Underwater`. Lens guards and ND filters are separate lens
accessories. `DiveBuddy` is a mounting accessory; Studio exposes it separately
and routes it through underwater housing correction. No distinct Dive Buddy
physical curve has been established. Recorded mount detection is not
established, so `Auto` currently resolves the mount to `None`; select
`DiveBuddy` explicitly when needed.

Each explicit component overrides its detected component. Detection uses the
recorded offset/accessory state, then an unambiguous encoded lens ID when that
state is absent. Stored guard results can resolve an automatic guard state. An
unresolved declaration can qualify for image-based resolution when the media is
available. Merely finding optional calibration profiles in metadata does not
prove which accessory was selected. Inconclusive detection and incompatible
combinations produce typed errors. A fully explicit request can override
inconclusive recorded accessory detection. Set housing, environment and lens
accessory explicitly. An automatic mount still resolves to `None`.

`MediaInfo.optics` reports detected choices, evidence, encoded lens ID and any
ambiguity during bounded probing, including recordings whose rendering is
unsupported. `ResolvedCalibration.optical_resolution` and `ExportResult.optics`
retain requested, detected and effective settings, source/target IDs and whether
sensor-crop normalization was applied. A recorded selection is evidence of a
firmware setting, not an independent visual measurement of installed hardware.

```rust
use insta360_rs::{Environment, Housing, OpticalConfig, StitchConfig};
let config = StitchConfig {
    optics: OpticalConfig {
        housing: Housing::DiveCasePro,
        environment: Environment::Underwater,
        ..OpticalConfig::default()
    },
    ..StitchConfig::default()
};
```

```python
from insta360_rs import Environment, Housing, OpticalConfig, StitchConfig

optics = OpticalConfig(housing=Housing.DIVE_CASE_PRO, environment=Environment.UNDERWATER)
config = StitchConfig(optics=optics)
```

CLI equivalents are `--housing dive-case-pro --environment underwater`.
`underwater_photogrammetry(Housing::Auto)` in Rust and
`StitchConfig.underwater_photogrammetry()` in Python preserve housing detection,
select the underwater environment, and leave color restoration off.

Use the Rust struct update syntax above to keep automatic accessory detection.
`OpticalConfig::new(housing, environment)` explicitly selects no lens or
mounting accessory. In Python, replace the immutable value by assigning a new
`OpticalConfig` to `config.optics`.

### Migrating existing configurations

Rename `OpticalSelection` to `OpticalConfig` and replace Rust calls to
`config.optical_selection()` with `config.optics`. Move the four former
top-level fields into `optics`, including in serialized SDK configurations. For
example, move `"environment": "Underwater"` into
`"optics": {"environment": "Underwater"}` and leave the other stitching settings
at the top level. Omitted optical fields stay automatic. Unknown fields,
including misplaced top-level overrides and the older `optical_setup` field,
produce an error. The four CLI flags are unchanged.

## Image-based resolution

`media::resolve_chapter_calibration` can supplement the metadata-only result for
an SDR panorama with an unresolved automatic guard or a generic dive housing.
For a simultaneous file pair, declarations from both lenses must permit the same
search. A conclusive, malformed or conflicting declaration on either lens
prevents an automatic image override. Explicit selections retain priority. A
guard declaration compares bare and shared protector geometry. A dive
declaration compares standard and Pro dive housings in air and water.
Unsupported conversions are excluded. This avoids inferring a housing from close
foreground parallax or claiming a precise material or ND strength from shared
geometry.

The SDK compares alignment of the two views under each factory calibration. It
seeks at fifths of the chapter, taking at most four distinct pairs and scaling
each lens to at most 768 pixels per axis. In each of 36 sectors, corresponding
rays are sampled at quarter-degree intervals. At least 200 valid samples and
four luminance codes of standard deviation are required. A sector votes when the
best correlation reaches 0.60 and beats the next candidate by 0.05 or more. A
winner needs a strict majority, at least eight votes and support from at least
two distinct pairs. Weak or ambiguous evidence requires manual selection. Media
preparation caches resolved calibrations for reuse across seeks within a
renderer or export attempt and checks cancellation between samples.

With conclusive metadata withheld in memory, the recording test estimates an X4
guard, X5 Pro in air and bare X6. When the overlap supports a guard, the report
sets `guard_material_unknown` and keeps `detected.lens_accessory` at `Auto`. The
effective selection uses `ProtectorAS` unless overridden. On X4 this selects the
average curve 108. Only a recorded or explicit material choice justifies the
distinct glass or plastic curves 106 and 107. The X5 result is an image
estimate. The original recording declares Pro underwater and retains that
setting under Auto. These examples exercise the independent alignment method.
They do not validate the vendor SVM or neural classifiers.

## Lens guards and ND filters

The [Studio conversion table](calibration.md#studio-guard-and-nd-conversion)
documents the supported factory sources and lens IDs. X4 uses separate plastic,
glass and mixed profiles. X5 and X6 share the same geometry for A and S guards
and ND filters within each camera. X4 Air preserves the bare lens supplier and
limits ND conversion to HJ. Tag 186 can provide a specific standalone ND16, ND32
or ND64 strength. Conflicting filter or automatic guard declarations across the
two inputs require an explicit selection. A generic diving housing requires a
matching recorded housing state, an unambiguous encoded dive profile or a
reliable match from image alignment to identify the model and medium.
Wide-angle, macro, anamorphic, telephoto and combined filter optics have no
qualified automatic panoramic conversion. Both probing and rendering report
ambiguous optics instead of silently using the bare lens. The new
filter-joystick and G01 protector states remain inspectable without an inferred
correction.

Use `LensProfile::mask_for_lens` with physical lens index 0 or 1. The
`mask_recipe` field describes lens 0 for compatibility. The worker assigns
different contours to the two guarded lenses. X4 and X4 Air use 11 and 7 knots,
while X5 and X6 use 4 and 5. For a matched pair, the final front knot and the
requested limit determine one outer angle. Each lens projects that angle with
its own intrinsics and retains its own lower contour. Studio arm64 `0x2890db8`,
`0x2893470` and `0x2895928` reuse the angle for both eyes. The dispatcher uses
96° for 106, 107, 140, 141 and 196. The image projection still clips at its
lens-specific FOV. CPU and GPU reuse the same prepared masks. Independent radius
tests check both circles with different focal lengths.

The X4 and X5 panoramic rear contours support a cooling shell. Studio arm64
`0xd0f4ac` gates the camera family and mode, and `0xd1070c` distinguishes
automatic and forced selection. For each file the SDK consults the stored
detection in tag 106 only when tag 105 is Auto (1). Explicit On (2) and Off (3)
override automatic evidence from either eye. Contradictory explicit choices or
conflicting automatic results without an explicit choice block affected
calibration. Unpack retains the original declarations. The SDK does not run
Studio's separate image detector. Bare X6 uses the group capture type to select
the bullet-time contour. Reports expose the effective `cooling_shell` and
`bullet_time` flags. Paired fixtures cover both input orders, and GPU checks
compare alternate masks with CPU output and repeated resource reuse.

## X5 standard and Pro correction

| Housing             | Underwater ID | Air ID | Native conversion selectors | Lower contour (azimuth, half FOV), degrees |
| ------------------- | ------------- | ------ | --------------------------- | ------------------------------------------ |
| Invisible Dive Case | 117           | 118    | 54 / 55                     | (0,90.5), (10,90.5), (20,91.8), (60,94)    |
| Dive Case Pro       | 119           | 120    | 56 / 57                     | (0,91), (10,91), (32,92.5), (55,93.5)      |

Metadata offset states 10/11 identify Pro underwater/air. They are distinct from
states for the earlier housing. The former implementation incorrectly mapped
state 10 to 117 and applied the earlier contour. Pro conversion now uses 119/120
and their exact native physical curves. Generic embedded profile names
`InvisibleDiveWater` and `InvisibleDiveAir` do not establish the Pro revision
and are not rebound to it by name. An offset already carrying the requested ID
is not converted twice. Per-unit principal points, extrinsics and non-radial
distortion remain unchanged. The target mirror parameter and radial fit come
from the first lens; each lens retains its own measured source scale.

Both standard and Pro conversion select their physical polynomial by lens ID,
using each lens's measured bare calibration to recover its physical-to-pixel
scale. A named metadata descriptor is not a replacement for that lookup. In
Studio 5.9.10 ARM64, `getV6DistortAndFocalFromLens` at `0x101838264` calls
`getCoeff` at `0x101166e24` through `0x101838340`. Its dispatch table at
`0x1036ff1ac` selects standard water 117 at `0x101167a3c`. That branch reads
`[0, 0.03072, 2.395e-5, 6.076e-8, -2.092e-9]`, identical to iOS SDK 1.10.4. The
source 113 lookup matches the recorded bare coefficients. There is no
metadata-descriptor override in that path.

The standard X5 recording metadata fixture
[`x5-standard-underwater.json`](../tests/fixtures/x5-standard-underwater.json)
retains the exact V6 calibration, relevant original profile bytes, sensor crop,
and sparse annotated physical-rim and scene points. Its embedded
`InvisibleDiveWater` polynomial evaluates to 2.92759078 at 90°, whereas native
117 evaluates to 2.86583292. Using the descriptor moved the projected boundary
outward enough to include visible housing. With the native curve, source pixel
(650, 2500) changes from full support to zero in both 2880-square lens masks;
independently selected scene points remain supported. The regression also checks
a 65-decimal independent reference fit, preservation of measured residual
distortion/extrinsics and sphere coverage. Sparse source annotations do not
certify the entire contour or equivalence to Studio export.

Standard housing Objective-C defaults provide full FOV 190/200 and blend 186.
For Pro, the inspected iOS template pipeline initializes overlap to 10 degrees;
`getLeftSphereAlpha` divides it into two 5-degree seam half-widths, represented
as full blend 190 in this library. Provenance is `TemplateBlenderBase`
constructor 0x16c9974, `getMapAndAlpha` 0x16cd480 and `getLeftSphereAlpha`
0x16cfb14 in SDK 1.10.4 arm64. This is a native template default, not proof that
every Studio UI/render-model override chooses it. A valid explicit metadata
blend angle takes precedence.

## Radial masks and sensor coordinates

Housing exclusion operates in source-fisheye coordinates. The variable-length
angular contour is projected using each lens's calibration, rasterized and
eroded on the lower hemisphere. Feathering uses the native L2 mask5 chamfer
distance field multiplied by `0.24390244483947754` and clamped to 1. CPU and GPU
consume the same prepared field. Invalid mask taps are excluded from bilinear
sampling and color statistics; valid taps are renormalized. The cache retains
one prepared pair per stitcher, bounded by the source dimensions. Cloned CPU
stitchers share that cache; `CpuStitcher` is no longer `Copy`.

The sensor crop in metadata is a separate coordinate mapping, not a rectangular
housing mask or an output crop. Native crop conversion scales pixel centers as
`(center+0.5)*scale-0.5`, subtracts centered crop margins and recorded offsets,
and updates source canvas dimensions before housing conversion. A current
calibration already in the destination canvas is not cropped again. V1 crop
conversion and unsupported source orientations are rejected explicitly. The
supplied X5 Pro recording uses a 5376→5312 sensor window and 3840-pixel decoded
lens images; those are different stages of the source mapping.

## Other cameras and remaining evidence limits

Camera names can be absent or unfamiliar when the recording contains a
compatible two-lens V1/V2/V3/V6 offset and the optical geometry is unambiguous.
Dual-track, two-file and explicitly identified horizontal packed panoramas share
the same pairing path. Motion checks run independently. HDR/PQ/HLG remain
unsupported. [10-bit SDR video](sequence-stitching.md#video-precision) requires
a compatible encoder. V1 uses the recovered native lens-ID degree-coefficient
dispatcher and shares normalized projection with V2. The resolved polynomial
provenance identifies dedicated V1 table rows, explicit native generic defaults
and recorded V2 coefficients; it does not claim per-camera or physical-housing
qualification. V1 sensor-crop conversion remains unsupported. See
[polynomial normalization](calibration.md) for the equations, native evidence
and calibration mutation/serialization contract.

X4 Invisible Dive Case uses encoded lens IDs 86 underwater and 87 in air, with
the same eleven-point Method2 source mask as X3. The resolver converts V6 source
71 on both families to either target using the shared source curve. The bare
masks differ and are replaced by the housing mask during conversion. X6 uses 198
underwater and 199 in air, with its own four-point Method2 mask and V6
converter. X6 water conversion sets the verified target mirror parameter and
radial model; air conversion fits the verified physical curve. These routes
preserve measured principal points and extrinsics. Already encoded matching
housing calibrations avoid conversion. Converting a bare V3 offset to these
housings remains unsupported.

Method2 interpolates boundary angles before projection; X5 Method3 interpolates
projected squared radii. CPU and GPU share the prepared result. The numerical
models, conversion tables and native provenance are documented in
[calibration](calibration.md#x4-and-x6-housing-conversion). Synthetic
calibration and CPU/GPU parity tests establish implementation contracts;
physical X4/X6 housing recordings have not been qualified.

X4 Air's bare V6 suppliers 131 (HJ) and 142 (LG) convert to 147/148 underwater
or 149/150 in air, respectively. The four encoded housing profiles use the
verified eleven-point Method2 mask. Air FOV is 200 degrees and water FOV 190;
both use the native template's 190-degree full blend support unless metadata
provides an override. Target fitting shares the first lens's mirror parameter
while retaining each lens's measured source scale. Guard-to-housing conversion
and changing an already converted housing to another medium remain explicit
errors. See the
[native supplier evidence](calibration.md#x4-air-supplier-housing-profiles).
Physical X4 Air housing recordings remain unqualified.

The catalog preserves further evidence without claiming complete algorithms: X2
spherical housing conversion is explicitly unsupported by the native SDK. G01
module classifiers expose distortion/environment selectors but do not supply an
interchangeable physical calibration. Missing values remain explicit.

## Opt-in underwater color restoration

`UnderwaterColorOptions` defaults to `Off`. Selecting a housing leaves this
setting unchanged. `Ai` accepts finite strength in [0, 1] and a named
`UnderwaterColorStyle` preset from A through D. Defaults are strength 1 and
preset A. Zero strength preserves the original bytes. Supplying controls with
Off is an error.

Restoration applies after any requested I-Log conversion. AI restoration on the
GPU applies its integer LUT before output conversion, retaining direct YUV
output; scheduled model updates read back only the analysis image for CPU
inference. CPU rendering uses the corresponding CPU restoration path.
Restoration never changes projected coordinates, source selection or seam
ownership. Color changes can still affect photometric matching, so the
underwater photogrammetry preset leaves restoration off.

The core `underwater::UnderwaterColorSession` API has no FFmpeg dependency.
Prepare it once with options, dimensions, a positive rational frame rate and an
`AssetProvider`, then call `process_rgb8` with packed RGB bytes and a finite
presentation time in seconds. Sessions retain their prepared buffers. Call
`reset` between unrelated images or recording chapters; non-increasing times
also reset history. Smoothing follows processed frames rather than elapsed
seconds. Frames must match the prepared dimensions, which are limited to 64
megapixels.

### AI models and execution

The optional `underwater-ai` feature executes independent, source-built MNN
3.6.2 sessions with Metal on macOS or Vulkan on Linux/Windows, with CPU
initialization and operator fallback. It never loads or links an Insta360
runtime library. Original encrypted model bytes and the complete style group are
integrity checked before native parsing. Model 197 is split across two
publishable data crates; reconstruction checks the whole original identity
before decoding. All original bytes, licenses, source-relative paths and hashes
remain in the asset manifests. Camera/platform qualification stays
`Unqualified`: explicit processing does not imply physical-camera or
Studio-export qualification.

| Studio model       | Original bytes | Original SHA-256                                                   | Selected output          |
| ------------------ | -------------: | ------------------------------------------------------------------ | ------------------------ |
| 197, neural preset |     15,009,214 | `53a24a86a41673adfbb56709cda53ec16584801d8918ad5ee0306f5027a92d5e` | `output`, `[1,3,289,17]` |
| 198, deep features |      7,574,990 | `0d9998552303ed52e7da489e126d6ac0884e7990fda05c14ae0e7ebb62afaf52` | `avgpool`, `[1,576]`     |

The desktop V1 wrapper encrypts the first and last 2000 model bytes using
AES-256 ECB. The decoded MNN payloads have their own verified hashes. Model
198's 365-component classifier output is not used. Feature input is RGB NCHW
`[1,3,224,224]`, normalized with ImageNet means `[0.485,0.456,0.406]` and
standard deviations `[0.229,0.224,0.225]`, then L2-normalized after inference.
Style matching uses the original nine-record, 576-component database: retain the
chosen style's original vector when its reference record is in the nearest five;
otherwise select the nearest record's transferred 256-component vector.

Model 197 takes `ctt_h_img=[1,3,289,17]` (the 17³ identity grid),
`ctt_l_img=[1,3,256,256]` (the resized image) and `sty_l_img=[1,1,1,256]`. Image
inputs are RGB NCHW divided by 255. Bilinear resizing uses pixel centers and
11-bit interpolation weights. The recovered precomputation defaults update the
model LUT every ten processed frames and rematch style every sixty frames; new
LUTs use 0.8 previous + 0.2 current smoothing. Reset starts with the first new
LUT. CIELab luminance blending uses 0.5, followed by the selected total strength
and an RGB integer tetrahedral LUT with stride 16.

Evidence includes Studio 5.9.10
`FilterHelper::CreateUnderwaterColorPrecompution` at arm64 address 0x100293bb0;
SDK `NeuralLutWrapper::Open` at 0x20a39d4, `GetStyleVecByIndex` at 0x20a4510,
`Process` at 0x20a48f8, `RunDeepFeatureExtractor` at 0x2d15994 and
`NeuralLutSmoothBase::GetFinalLUT` at 0x1d62d04. These describe the recovered
CPU precomputation settings, not every Studio editor override, cached analysis
workflow or GPU backend.

The private C++ shim validates input names, shapes, float types and output
shapes, copies tensors through persistent host buffers, and catches exceptions
before returning through C. Rust verifies slice lengths and finite inputs;
non-finite outputs become typed errors. Models are exclusively owned by one job,
can move between threads, and cannot run concurrently through shared access. No
Rust buffer pointer is retained by native code.

AquaVision models 197 and 198 execute with one CPU thread in their owning
session. Studio seam model 13001 also uses one thread. Models and tensors are
reused, and high-precision inference is unchanged. The GPU renderer accelerates
pixel processing separately. This policy avoids synchronization through MNN's
shared spin/yield worker pool. Multithreaded sessions showed severe latency
spikes under contention on the tested host; this does not establish that one
thread is fastest on every machine or isolate the operating system's scheduling
contribution.

Fresh-process release measurements on the contended macOS ARM64 host gave
one-thread medians of 4.68 ms for feature extraction and 13.36 ms for preset
inference at 1280×640, with a 35.87 ms maximum preset sample. Two-thread feature
extraction had a 1766 ms median at that size. Four-thread preset inference at
2560×1280 had a 306.85 ms median and an 825.46 ms maximum. These phase timings
justify prioritizing predictable update latency on this host; they are not
application FPS measurements or an isolated-host performance guarantee.

The diagnostic phase benchmark retains explicit one-, two- and four-thread
budgets and constructs each model only once outside timed inference. Each budget
must run in a fresh process with `INSTA360_BENCH_CPU_THREADS`: MNN's
[process-global CPU worker pool](https://github.com/alibaba/MNN/blob/d407447ed56c4121a11ccbd266dc184ca1ead0c2/source/backend/cpu/ThreadPool.cpp)
keeps the size of its first multithreaded session and clamps later larger
requests. The benchmark reports and asserts the runtime's effective thread
counts for both models. Sequential same-process labels are insufficient;
end-to-end latency must also be checked before changing the production budget.

MNN can select different FP32 convolution algorithms for different thread
budgets, so high precision does not guarantee identical floating-point results.
Small changes at byte-rounding thresholds can change a quantized LUT entry. One-
versus four-thread regression tests preserve the complete tensor tolerance
(`0.0005 + abs(reference) * 0.0005`), exact style selection and inference
cadence, and a maximum difference of one byte per LUT or restored RGB channel
across all four styles and both temporal schedules. Integer tetrahedral
interpolation does not amplify the maximum vertex difference. This numerical
contract is separate from byte-exact CPU/GPU pixel processing when both use the
same prepared LUT. The numerical session comparison and complete model reference
test each run as an exact ignored-test selector in a fresh process during
shipping checks. They create the maximum four-thread session first and assert
effective thread counts; running them amid unrelated session-creation tests
could reuse a smaller pool.

Tests cover original/decoded identities, malformed resources, channel order, all
six tetrahedral branches, independent scalar arithmetic and MNN tensor reference
values, all four styles, temporal updates/reset, invalid public options and
stable AI buffer allocations across repeated frames. These tests establish those
contracts. Full numerical parity with Studio exports, real underwater recordings
and physical GPU paths has not been demonstrated.

### GPU pixel processing and CPU fallback

With `media,gpu,underwater-ai`, the media renderer uses the same prepared neural
session for GPU and CPU restoration. GPU stitching retains its quantized RGB
pixels, applies the exact integer tetrahedral LUT, and then packs RGB or
converts to encoder-ready BT.709 YUV. Only model-update frames read back the
exact 224×224 analysis image (150,528 bytes). LUT preparation remains on CPU.
MNN independently selects its inference backend; selecting a GPU renderer does
not establish which backend executes the neural models.

The GPU resize uses the same CPU-generated 11-bit axis weights as the reference
resize. Its integer shader preserves tetrahedral branch ties, signed division
toward zero, channel order and output quantization. Frame dimensions, LUT
buffers, bindings and unchanged LUT contents are reused. A borrowed restoration
transaction commits after successful output readback; abandoning a frame resets
its history without reopening models. This supports an unpublished Auto-backend
CPU retry.

CPU rendering uses the 17³ integer LUT with step 16. It uses bounded Rayon
blocks for large images. The two renderers share inference cadence, smoothing,
model precision, style and strength.

GPU byte comparisons, temporal transaction tests and media RGB/YUV integration
tests qualify these implementation contracts separately from visual Studio
parity. Benchmark model phases and pixel application separately, then measure
advancing frames through the consuming application's decode/display pipeline.

### Classifier evidence

The camera-specific SVM preprocessing, C9 models 27001–27005 and their decision
rules remain unqualified. The [source inventory](insv-evidence/sources.json)
records their identities. Image alignment uses the projection geometry directly.
The X5 bare contour represents the observed flow version below seven. Separate
selfie-stick passes and other flow versions need independent qualification.
Native artifacts also contain underwater-scene models and preview-only
capability checks. Android preview restrictions do not define offline export
support. See [asset usage](asset-usage.md), [calibration](calibration.md) and
[testing](testing.md) for implementation and qualification boundaries.
