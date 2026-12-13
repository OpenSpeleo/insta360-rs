# X4 capture metadata

The LFS X4 recording carries capture settings in V3 trailer record 1. Its
protobuf message is `insta360.messages.ExtraMetadata`. The field numbers, wire
types, nested messages and enum names below were checked against the
`extra_info.proto` file descriptor shipped in Insta360 Studio's macOS
`Contents/Frameworks/libstudio_worker.dylib`. The
[descriptor inventory](insv-evidence/extra-info.json) and
[source hashes](insv-evidence/metadata-sources.json) identify both worker slices
and the matching Studio main executable. Runtime decoding uses portable Rust.

`InsvMetadata::capture_details()` returns the supplemental declarations in wire
order. Its JSON form is an array of single-key objects. Enum entries carry the
recorded integer and the descriptor name. Future values retain the integer and
have a null name. Unknown or malformed fields remain available in
`unknown_fields`, including bytes of nested messages with extensions. This also
preserves the wire inventory for consumers written before the additional
settings were decoded. Capture settings describe what the camera declared; track
sample tables determine frame counts, dimensions and playback timing.

| Fields         | Capture declarations in the recording                                                                                                                                                                                                                            |
| -------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| 7, 9, 10, 93   | Raw creation-time number, declared file size, total time and total milliseconds. The declared file size ends at the start of the bare trailer.                                                                                                                   |
| 11, 14, 31, 36 | GPS payload, older gyro payload, factory IMU calibration and first GPS timestamp.                                                                                                                                                                                |
| 18, 19, 44     | Camera-button trigger and 2880 × 2880 dimension and resolution messages.                                                                                                                                                                                         |
| 41, 42, 46–49  | Selfie and online FlowState flags, camera posture, field-of-view preset, distance and field of view. Distance and field of view remain recorded floating-point values.                                                                                           |
| 51, 57, 61     | IMU model, focus-sensor selection and adaptive-denoise audio mode.                                                                                                                                                                                               |
| 75, 81, 84, 89 | YUV thumbnail declaration, stitched thumbnail setting, thumbnail-cutting and favorite flags. Actual thumbnail payload identification is independent.                                                                                                             |
| 98             | Each continuation record provides first and last camera and GPS timestamps, reported frames, time scale and submedia type. Absent nested fields remain absent. This file declares 518 frames in that record and has 517 sample entries in each BMFF video track. |
| 105–107, 119   | Cooling cover selection and detected state, AI switch and watermark setting.                                                                                                                                                                                     |

Gamma, recording group and split declarations (22, 26, 88) use the existing
`InsvMetadata` fields. Tag 31 uses the existing motion profile's
`factory_calibration()` accessor. It exposes the six recorded values and final
timestamp without assigning undocumented bias semantics. The vendor schema
defines tags 11 and 14 as byte strings. The capture details give lengths; the
wire inventory retains their exact contents. The X4 sample has 24 zero GPS bytes
and a zero-length older gyro payload. No geographic fix or additional motion
samples can be inferred from those fields.

The parser reuses the metadata byte, field-count and nested message bounds. The
fixture test checks every supplemental declaration, including enum codes, native
units and repeated-message structure. Synthetic checks cover unknown enum
values, malformed dimensions, wrong wire types, retained nested extensions and
repeated values. These settings are descriptive. A recorded audio, AI or
thumbnail setting does not by itself implement a processing algorithm.
