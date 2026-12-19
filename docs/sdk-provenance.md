# Literal SDK and Studio copy inventory

## Scope

This inventory covers the licensed files and embedded Studio catalog in
`data/*/assets/`. The large underwater model is stored in two contiguous parts
to keep each publishable crate below its archive budget. Reimplemented behavior
and inferred formats are outside this inventory.

## Copied resources

The six data crates contain **48 payloads from 47 original resources totaling
55,105,442 bytes** (about 53 MiB). These represent 46 files and one embedded
catalog. The [combined manifest](../src-rust/assets/model-bundle.json) records
logical provider paths, roles, release identities, original source paths,
lengths and SHA-256 digests. Each data crate also ships its own manifest.

| Verified source | Resources                                                                  | Count |
| --------------- | -------------------------------------------------------------------------- | ----: |
| Linux CameraSDK | Camera configuration JSON files                                            |    10 |
| Linux MediaSDK  | Air defringe MNN                                                           |     1 |
| Insta360 Studio | ColorPlus, deflicker, standard defringe and JPEG denoise                   |     4 |
| Insta360 Studio | Camera accessory and cooling-shell OpenCV XML models                       |    12 |
| Insta360 Studio | Desktop model catalog                                                      |     1 |
| Insta360 Studio | Ace Pro 2, Luna, X5 and X6 I-Log-to-Rec.709 CUBEs                          |     4 |
| Insta360 Studio | Sharpening parameters                                                      |     1 |
| Insta360 Studio | Two underwater models, vector database, style manifest and four style PNGs |     8 |
| Insta360 Studio | Video model 13001 and its five-file CoreML group                           |     6 |

## Panoramic INSV source comparison

The supplied Studio 6.1.2 macOS bundle takes precedence in this comparison.
Linux CameraSDK 2.2.4 and MediaSDK 3.2.0 supply camera configurations and
corroborating model data. The manifest preserves the original import release and
path. Assets first acquired from an earlier release retain that history even if
the supplied distribution matches byte-for-byte. The table uses current sources
with Studio first for every exact match.

Of the 48 stored payloads, 37 have a Studio source match, ten match CameraSDK
and one matches MediaSDK alone. The two model 197 slices share one original
source, leaving 36 Studio resources. The ten CameraSDK paths include a
byte-identical pair for One R and One RS 577. They retain independent camera
keys. The [bundle evidence](insv-evidence/sources.json) lists all matches for
each original in priority order.

- The `studio-model-catalog` resource at `catalog/model_info.json` contains the
  87 desktop `model_config` entries. The six UTF-8 literals beginning at file
  offset `0xd0f33ac` in the supplied `libstudio_worker.dylib` join in order,
  excluding their NUL separators. The resulting 38,829 bytes match the desktop
  catalog in `studio-main` at file offset `0xcff0697` and have SHA-256
  `e7feee6407b1b376366f8c29c20b4e46e16f55afcff5f7c0f87d5506b342ba09`. The
  catalog indexes resources for multiple platforms. A catalog entry alone does
  not indicate that a model is bundled or executable.
- The [core manifest](../data/core/model-bundle.json) identifies all ten
  CameraSDK files. Seven remain byte-identical, including X4 and X5. X4 Air
  changed bytes while retaining the same parsed JSON. In the OneRS 283 spherical
  normal-video list, `6144_3072_30` replaces the earlier `5888_2880_30`,
  `3968_1920_30` and `3840_1920_50` entries. X6 `Sphere01F` adds `3840_1920_120`
  in normal video and slow-motion entries at 100, 120 and 200 fps for 3840×1920.
  Its color-mode dependencies also change. These are capture capabilities.
  Recorded offsets, dimensions, timestamps and color metadata still govern
  processing.
- The X6 Studio CUBE contains 65³ samples and is separate from the existing X5
  table. Studio also confirms the existing sharpening parameters, all four style
  images, style manifest, vector database and both underwater neural models by
  SHA-256.
- Studio matches all twelve stored XML classifiers exactly, including
  `data/761dd84e.xml.xml`. The ten Linux MediaSDK XML counterparts differ only
  in CRLF line endings. Retaining the Studio bytes avoids duplicate classifiers.
  The arm64 worker path resolver at `0xcad9e4` requests `/761dd84e.xml` for X5
  and X4 Air torch mode. The packaged file has a second extension.
  `BundledAssetProvider` resolves both Studio spellings and the canonical
  `models/cameraaccessory/761dd84e.xml` path to the same bytes. The catalog
  string for 8011 differs again. Similarity of names cannot prove an independent
  hash match.
- Studio MNN IDs 54, 58, 207 and 218 match MediaSDK ColorPlus, JPEG denoise,
  deflicker and standard defringe respectively. The Air defringe MNN matches
  Linux only. Studio has separately compiled defringe collections. IDs 214 and
  13001 also match MediaSDK, bringing the total to six of its seven `.ins`
  files. See [processing contracts](asset-usage.md#colorplus-and-deflicker) for
  the active color and temporal filters.
- The [video manifest](../data/ai-stitch-video/model-bundle.json) identifies
  Studio model 13001 and its CoreML companions. The same MNN bytes appear as
  `models/model_clean_video_v2_5_1_20260616.ins` on Linux and were already
  bundled under `desktop-ai-stitcher`. The video data crate now owns that
  payload at its existing provider path. There is one copy and one active video
  model. The distinct still-image branch is outside panoramic video extraction.

Whole-file payloads retain original bytes and line endings with equal source and
stored hashes. The 15,009,214-byte underwater model 197 uses two contiguous
original-byte ranges split at 8,000,000 bytes. Both entries retain the whole
source hash. Tests verify the parts, ordered coverage and reassembled SHA-256.
The runtime decodes models in memory at explicit AI startup.

No vendor source, shader, header, executable, or runtime library was copied. The
CoreML resources are compiled model data. SDK sample media, Studio UI resources,
and Studio's older or redundant compiled model variants are outside this bundle.

## Studio classifier paths

The worker's arm64 `studio::util::PathResolver` helpers refer to short filenames
directly. Their literal paths and the files in Studio's `data` directory
identify the stored XML resources independently of the longer desktop catalog
names.

| Resolver role                         | Worker offset | Studio filename       |
| ------------------------------------- | ------------- | --------------------- |
| Accessory SVM                         | `0xcad0b4`    | `0db3a7a0.xml`        |
| Accessory classifier                  | `0xcad300`    | `d1f3e452.xml`        |
| X3 and X4 dive housing                | `0xcad54c`    | `79e7d25b.xml`        |
| X5 and X4 Air dive housing            | `0xcad798`    | `2780de8f.xml`        |
| X5 and X4 Air torch-mode dive housing | `0xcad9e4`    | `761dd84e.xml.xml`    |
| Floaty stick                          | `0xcae53c`    | `0e38bc62.xml`        |
| 5.7K heat, bare                       | `0xcaf39c`    | `0810e5c7.xml`        |
| 5.7K heat, protector                  | `0xcaf5e8`    | `bc29340e.xml`        |
| 8K heat, bare                         | `0xcaf834`    | `e6e1de02.xml`        |
| 8K heat, protector                    | `0xcafa80`    | `7105bb47.xml`        |
| X5 heat                               | `0xcafccc`    | `heatX5_d1790022.xml` |

The twelfth stored classifier, `616ea2f7.xml`, has a Studio hash match but no
confirmed selection among these helpers. The Linux package contains ten of the
twelve classifiers after line-ending normalization, excluding that file and the
floaty-stick resource. These filename matches do not establish preprocessing or
detector thresholds.

## Reviewing a new desktop distribution

The [source comparison](insv-evidence/sources.json) covers 9,846 regular files
in the four supplied trees and separately hashes 60 regular files from the
MediaSDK Debian data archive. The archive's 17 model files match its unpacked
counterparts. The [audit](../scripts/audit_assets.py) streams the package
without installing it, checks both catalog copies and reconstructs the original
stored resources. From the SDK root, run

```sh
python3 scripts/audit_assets.py /path/to/insta360
```

The default operation compares against the checked-in evidence. Pass `--write`
to regenerate it after reviewing the changed SDKs. The two catalog offsets are
release-specific. A changed catalog or unrecognized package structure requires
review before regenerating.

The 87 IDs cover 137 platform variants. Studio contains 41 of 69 MNN files and
35 of 38 CoreML packages at their literal paths. None of 19 ONNX or 11 XML
variants have a literal path under `data/models`. Overall, 68 IDs have a literal
variant. The evidence separately lists the 53 regular files from 16 additional
top-level items in that directory. Entries use per-file digests, with aggregate
tree digests for the nested defringe collections 220, 232 and 235. Platform
declarations indicate intended applicability. Only verified files with matching
processing contracts can run.

Sort relative paths by their case-sensitive components, as in Python's
`sorted(paths, key=lambda path: path.parts)`. This keeps the contents of a
directory together even if a sibling name shares its prefix. Compute the tree
digest over one UTF-8 line per regular file using
`<lowercase SHA-256>  <relative path>\n` with forward slashes. Skip symlinks.
The inventory compares file contents independently of release labels. The
whole-file hash for each split model refers to the reassembled input. In the
model table, `present: false` refers to the literal catalog path under
`data/models`. XML detectors can be stored elsewhere under a shortened name.
Their exact payload matches are listed separately.

Ghidra analysis of the arm64 worker and Hopper inspection of the x86-64 slice
were used to cross-check the desktop evidence. Addresses below are arm64 worker
image offsets unless specifically labeled as file offsets. The
[metadata inventory](insv-evidence/extra-info.json) pins the worker, the
31,382-byte `extra_info.proto` descriptor at file offset `0xca8cf6c`, and its
imported declarations.

| Native entry                                                                                 | Consequence for 360 INSV                                                                                                                                                                                             |
| -------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `MetadataSDK::IsSupportAIStitching` at `0xd0f2fc` and `FootageSupportAiStitch` at `0xb0dc8c` | X3, X4, X5, X4 Air and C9 use the ordinary supported family. Separate DE and DM branches do not qualify those cameras for that model.                                                                                |
| `IsSupportAiStitching30` at `0xafaf30`                                                       | This helper returns false. The AI 3.0 branch is separate from the active normal-video model.                                                                                                                         |
| `RunC9DiveShellLensDetection` at `0xbdbe98` and `getC9DiveAndG01ModelPaths` at `0xcb1f9c`    | IDs 27001–27005 identify a distinct X6 classifier pipeline. File hashes do not qualify its preprocessing, thresholds or labels. Resolve recorded evidence and explicit optics without synthesizing detector results. |
| `ProtectionCaseOffset` at `0xd9634c`                                                         | Guard and ND configurations can share an optical ID. See the [camera and housing registry](housing-catalog.md).                                                                                                      |
| `FixedExposureRawData::SystemTimestampMsFromVideoPts` around `0x1470d70`                     | Apply trim after selecting the nearest exposure on the normalized channel. See [exposure alignment](stabilization.md#aligning-exposure-indexed-recordings).                                                          |

Camera recognition, calibration and actual media qualification have distinct
evidence. The catalog in [calibration](calibration.md) separates additional
identities from renderable profiles. The real recording corpus qualifies only
the listed X4, X4 Air, X5 and X6 modes. It cannot establish output parity for
every housing, camera firmware, or recording mode.

## Verification and licensing

Bundled provider tests verify all manifest lengths and hashes and parse every
SVM XML file. They require the complete six-member video group and nine-member
underwater AI group. The underwater group spans data crates and is declared in
the aggregate manifest. Tests compare each subset inventory with the aggregate
and check for duplicate provider paths. See [packaging](packaging.md) for the
split and [video model audit](ai-stitching-model.md) for model selection,
decoded identity, preprocessing and independent tensor checks.

Vendor licensing covers the copied resources. The project's Apache-2.0 license
covers project-authored code. See [NOTICE.md](../NOTICE.md).
