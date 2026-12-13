# Video AI stitching model

The optional `ai-stitching` feature executes Studio's panoramic video model
13001 through the independently built, pinned MNN 3.6.2 engine. It shares model
decoding, tensor ownership, validation and native error handling with
`underwater-ai`. Neither feature loads Insta360 executable code. A model session
belongs to one render planner and is reused. Inference prefers Metal on macOS
and Vulkan on Linux/Windows, with high precision and a one-thread CPU fallback
for unavailable initialization and unsupported operators. The stitch-renderer
choice does not control the model backend. The adapter queries the actual main
session backend through `SeamModel::inference_backend()` (`cpu`, `metal` or
`vulkan`). Individual unsupported operators may still execute on CPU.

`seam_ai::SeamModel::new()` verifies the original and decoded model identities
before creating a session. `infer()` accepts four NCHW float32 tensors and
returns both directional flow tensors. It rejects malformed tensor lengths,
nonfinite inputs, grayscale outside 0–255 and masks outside 0–1. The native
adapter checks tensor types/shapes, transfers through reusable CAFFE-layout host
buffers, verifies all output values and publishes results only after both
outputs succeed. No model data is downloaded or discovered in the installed app
at runtime.

| Tensor               | Shape          | Meaning                                               |
| -------------------- | -------------- | ----------------------------------------------------- |
| `input_0`, `input_1` | `[1,3,544,64]` | Byte grayscale intensity replicated into three planes |
| `mask_0`, `mask_1`   | `[1,1,544,64]` | Source support, 0–1                                   |
| `flow_f`, `flow_b`   | `[1,2,136,16]` | Horizontal then vertical flow, in the output grid     |

Input preparation is part of stitching correctness. These are grayscale 0–255
tensors, with no RGB normalization or mean subtraction. The native model adapter
resizes incoming grayscale and mask belts with linear interpolation, scales
masks by 1/255, and copies each grayscale byte into all three planes. Its flow
postprocessor interleaves x/y with unit scale. The native higher layer resizes
flows and scales their horizontal and vertical components by the corresponding
grid-size ratios. A positive forward horizontal flow tracks an image feature
displaced right in the second image; the backward flow has the opposite
direction. Synthetic translations confirm both channel directions, while also
showing that estimated magnitude depends on texture.

## Native pipeline evidence and qualification boundary

The supplied Studio macOS executable `Contents/MacOS/studio-main` has SHA-256
`5c69ac6554ad06c8a2c19a4a36b5664f5d64decb67bb2e3f4f791a6237c5cb75`. The table
gives ARM64 virtual addresses in that image. The video path in
`UpdateModelTypeByOptimizationSetting` calls the selector with the AI 3.0 switch
cleared. For standard panoramic video, including X4, X5 and X6, the selector
returns model ID 13001. A frame exported to JPEG remains a video input. The
image branch selects 214. The separate DE/DM and AI 3.0 branches select
1100/1101 and 2000 respectively. They are outside this video profile.

| Symbol                                                   | ARM64 address                | Observed contract                                                                      |
| -------------------------------------------------------- | ---------------------------- | -------------------------------------------------------------------------------------- |
| `UpdateModelTypeByOptimizationSetting`                   | `0x1008ee4b4`                | Selector call using the video predicate                                                |
| `PathBusinessResolver::GetAIStitchingModelFile`          | `0x100979724`, `0x1009798d0` | Normal video selects 13001 and the catalog maps that ID to its MNN and CoreML assets   |
| `ModelDencrypt::DecryptModelV2`                          | `0x103f03768`                | Wrapped edges and separate middle region with a nine-byte footer                       |
| `MNNAIFlowV2::EstimateWithMask`                          | `0x103cff458`                | Four fixed-size inputs with linear resizing                                            |
| `FlowProcess::PreprocessBelt`                            | `0x103cf5858`                | Three grayscale planes with unit scale and zero mean                                   |
| `FlowProcess::PreprocessMask`                            | `0x103cf5d34`                | Grayscale mask bytes converted to floating coverage                                    |
| `MNNAIFlowV2::CalcFlows`, `FlowProcess::PostprocessFlow` | `0x103cfef78`, `0x103cf6468` | Two directional outputs with two channels and unit scales                              |
| `SeamlessBlenderImpl::setImage` (pair)                   | `0x103068938`, `0x103069224` | Three-channel source converted by OpenCV BGR2GRAY                                      |
| `SeamlessBlenderImpl::init`                              | `0x10303cb18`, `0x10303cee4` | Vertical belt angular domain −110° through 290° with mode-dependent working dimensions |
| `SeamlessBlenderImpl::getLeftLine2SphereMap`             | `0x103046488`                | Rotated belt mapping                                                                   |
| `SeamlessBlenderImpl::setAIFlowMap`                      | `0x103055d08`                | Separate flow resizing and component scaling before compositing                        |

The native cylindrical projection uses a horizontal coordinate proportional to
`−X / sqrt(Y² + Z²)` in the rotated belt frame and an angular vertical
coordinate derived from `atan2(−Y,Z)`. It is not a strip sampled uniformly in
colatitude. The base working dimensions are 180×3240, with speed levels scaling
those to 60×1080 or 90×1620. The 400° angular extent includes repeated coverage;
the model adapter itself does not append 16-row padding to a 512-row strip.

The portable video profile fixes the native speed-0 working dimensions at
60×1080 and scale 1. Its azimuth step is `400/1079` degrees and cylindrical
focal length is `1079/400 * 180/pi` pixels. This gives a cross-seam half-angle
`atan(29.5/focal)`, about 10.8 degrees, derived from the native projection
rather than an independent guessed angular width. Native speed-1 and speed-2
choices change working resolution and slightly change endpoint sampling, while
real-time speed flags can change angular scale as well. The portable profile
does not inherit those app runtime flags. A fixed analysis profile also keeps
thumbnail and final export geometry independent of requested output size.

The lens-0 orientation supplies a stable reference frame: local `[x,y,z]` maps
to cylindrical `[X,Y,Z]=[z,−y,x]`, so the lens optical axis is the cylinder
axis. This is the portable profile's orientation convention, not a claim that
every Studio camera profile chooses the same azimuth origin. The 400-degree
domain provides two model estimates in the repeated 40-degree sector;
edge-weighted averaging prevents an abrupt periodic cut. Inference proposals
need near-complete source support, local texture, forward/backward consistency
and photometric agreement. The photometric test requires improvement or accepts
a mean absolute error of at most two intensity levels across its nine samples,
allowing limited byte-rounding noise. Failed regions retain calibrated geometry.
Accepted proposals are converted to the shared spherical correction field, and
the common renderer validation rejects foldovers and excessive displacement.

Source RGB samples use BT.601 grayscale and byte rounding; non-RGB sources use
the same mask-aware color reconstruction first. This establishes one portable
color convention across source formats rather than depending on an app's
decoded-Y path. Native byte/resize rounding can differ by an intensity unit. The
implementation is an independently tested video stitching profile, not a
pixel-equivalence claim for all Studio runtime settings.

`seam_ai::unavailable_reason()` is the inexpensive authority used by capability
reports and bindings. A compiled engine is separate from completed stitching
qualification. The implemented video profile passes the tensor and rendered
geometry checks below. Missing features remain explicit capability errors
without selecting a different algorithm silently. Camera/image release
qualification still requires rendered comparisons in addition to the numerical
contracts.

## Original resources

The `insta360-rs-data-ai-stitch-video` package holds the six files of the
`ai-seam-studio-video-13001` group, totaling 3,188,775 bytes. The aggregate and
subset `model-bundle.json` manifests record original Studio paths, lengths,
release and SHA-256 digests. The Linux SDK desktop model is byte-identical to
the Studio MNN file. The provider keeps its existing `desktop-ai-stitcher`
identity and `models/ai_stitcher.ins` path and stores one copy in the video
package. The five original CoreML files include the compiled metadata and
analytics, encoded metadata and program, and weights. They are retained for
reference. The runtime uses MNN exclusively.

The original MNN file contains 2,034,051 bytes with SHA-256
`c737532cc40757435ff395de0e82dfd45c603d9320b5447c96139cc6d2c36869`. The loader
validates this identity before examining the V2 container. It checks the footer,
both edge markers and the two edge lengths against this specific model. The
decoded 2,034,040-byte buffer must have SHA-256
`60689fd68cd0c8eba684604ebd8162f31b519bf252026b7c3416d2db25148e2a` before the
native interpreter receives it. The V1 underwater models retain their separate
layout. The planner has one video model and no fallback to another model ID.
Calibration, optical profile and housing masks still come from the source
recording and the corresponding camera profile.

## Verification

`tests/reference/seam-model-reference.cpp` invokes the pinned MNN Interpreter
directly without the Rust adapter or C shim. Its seven deterministic grayscale
cases cover zero motion, signed horizontal/vertical translations, diagonal
translation and unequal masks. The checked-in fixture contains every output
float. Rust compares all values with absolute and relative tolerances, verifies
session reuse, tests known flow directions, and exercises invalid tensors and
corrupt/unknown model identities. Existing underwater full-tensor references
also cover regression of the shared engine. The isolated
`seam_ai::tests::gpu_every_flow_value_matches_independent_direct_mnn_reference`
test repeats the same complete comparison on a strict GPU session and recreates
it to check lifecycle. `INSTA360_RS_REQUIRE_MNN_GPU=1` makes missing GPU support
a failure. Otherwise the test reports a skip. The CPU and Metal comparisons use
the same tolerances and all 60,928 values of the model 13001 fixture.

The AI producer tests independently check cylindrical coordinates, half-pixel
resize sampling, quarter-grid flow scaling, directional conversion, occlusion
rejection and a real model inference through confidence filtering into the
spherical field. Rendered synthetic spherical charts require more than 5%
accepted correction coverage and more than 10% geometric error reduction, with
deterministic repeated plans. Rotated and resized CPU/GPU correction effects
(each measured against that backend's fixed-calibration render) must agree with
mean absolute error below 0.2 and maximum at most 8 byte levels. Total error
must be less than half the CPU correction magnitude, rejecting an ignored
correction even when its effect fits the absolute budget. Baseline renderer
parity is tested separately. These checks passed on macOS ARM64. They cover the
portable video profile; cross-platform execution remains part of the release
matrix.

See [reference provenance](../tests/reference/README.md) for the exact recipe,
fixture format and regeneration command. These numerical checks establish the
adapter's correctness independently of camera/rendering qualification and visual
comparison against Studio output.
