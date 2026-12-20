# Insta360 INSV format specification

## Scope and conventions

This document defines the INSV recording layouts, ISO Base Media File Format
(ISO-BMFF) media structure, ExtraInfo tail versions 2 and 3, metadata fields,
calibration encodings, and telemetry layouts used by this project. It covers
ordinary 360-video recordings from ONE X, ONE X2, X3, X4, X4 Air, X5, and X6.
Low-resolution `.lrv` proxies and related `.mp4` media are described where they
affect recording discovery.

**MUST**, **MUST NOT**, **SHOULD**, and **MAY** specify reader and writer
requirements within the profiles defined here. A payload marked **opaque** has
known framing but no complete semantic encoding defined in this document.
Preserving an opaque payload does not imply support for processing its contents.
The final implementation-support section distinguishes these requirements from
what `insta360-rs` currently implements.

Byte offsets are zero-based. Ranges use an exclusive end. Integer widths are
exact: `u8`, `u16`, `u32`, and `u64` are unsigned; `i32` and `i64` are signed.
`f32` and `f64` are IEEE-754 binary floating-point values. **BE** means
big-endian; **LE** means little-endian. Binary structures have no implicit
alignment or padding. Text signatures contain exactly the stated bytes, without
a terminating NUL.

The following version spaces are independent:

| Identifier             | Meaning                                             | Values described here           |
| ---------------------- | --------------------------------------------------- | ------------------------------- |
| Recording layout       | Distribution of lens images across files and tracks | Packed, split-file, multi-track |
| ExtraInfo version      | Tail framing                                        | 2, 3                            |
| Record format          | Encoding of one tail payload                        | Interpreted per record ID       |
| Calibration generation | Lens parameter serialization and projection family  | V1, V2, V3, V6                  |
| Camera generation      | Camera model                                        | ONE X through X6                |

A camera model or file extension MUST NOT be used to infer any of the other
version spaces without inspecting the file.

## Recording layouts and format capabilities

An INSV file contains encoded media tracks and camera-specific ExtraInfo data.
Lens images are encoded samples within tracks; they are not nested MP4 files.
The media and ExtraInfo regions have separate validity: damaged or absent
ExtraInfo can leave the media playable while preventing calibrated stitching or
stabilization.

| Layout                | Main files per segment | Lens-image organization                                              | Processing requirement                                                  |
| --------------------- | ---------------------: | -------------------------------------------------------------------- | ----------------------------------------------------------------------- |
| Packed dual fisheye   |                      1 | Two fisheye views in one decoded pixel buffer, commonly side by side | Identify each lens region and apply the correct crop/calibration        |
| Split-file pair       |                      2 | One lens stream in each of the `_00_` and `_10_` files               | Open both files, obtain primary metadata, and synchronize their samples |
| Multi-track           |                      1 | Two video tracks, one per lens                                       | Decode both tracks and apply recorded track order                       |
| Single-lens or planar |         Mode-dependent | One selected lens or already processed view                          | Inspect projection/category; do not assume two-lens stitching           |

```text
Packed                         Split-file                       Multi-track
recording.insv                 VID_..._00_....insv               recording.insv
  video: [lens A | lens B]        video: lens 00                   video track 0
  optional audio/data            primary metadata                 video track 1
  ExtraInfo                    VID_..._10_....insv                 optional audio/data
                                 video: lens 10                   ExtraInfo
                                 companion metadata
```

Packed frames describe decoded image organization. They do not establish the
track count of every lower-resolution or special recording mode.

| File kind    | Purpose                                             | Media organization                     | ExtraInfo handling                                                    |
| ------------ | --------------------------------------------------- | -------------------------------------- | --------------------------------------------------------------------- |
| `.insv` main | Original camera video                               | Any applicable recording layout above  | Required when processing depends on embedded calibration or telemetry |
| `.lrv` proxy | Optional low-resolution preview of a main recording | Can contain both fisheyes in one frame | Probe independently; do not assume it duplicates the main tail        |
| `.mp4`       | Generic media or rendered export                    | Inspect tracks and projection          | Extension alone does not indicate whether camera data survives        |

Renaming `.insv` to `.mp4` changes no bytes and performs no stitching. A player
may show only one video track of a multi-track recording. A generic remux can
retain encoded media while dropping ExtraInfo.

### Camera and mode compatibility

The table describes ordinary 360-video capture. Capture-resolution labels refer
to a recording mode or intended output, not necessarily the coded dimensions of
a stored lens track.

| Camera      | Ordinary main-file organization                                        | Relevant format variations                                                       |
| ----------- | ---------------------------------------------------------------------- | -------------------------------------------------------------------------------- |
| ONE X (X1)  | At 5.7K and above, `_00_`/`_10_` split pair; below 5.7K, one main file | Packed lower-resolution frames; optional second thumbnail and frame-time records |
| ONE X2 (X2) | At 5.7K and above, split pair; below 5.7K, one main file               | Current/original V2 and V3 calibration can coexist; inspect actual fields        |
| X3          | At 5.7K and above, split pair; below 5.7K, one main file               | Camera-specific inertial coordinates and lens-guard states                       |
| X4          | One file with two lens video tracks                                    | High-resolution modes, including 8K; accessory-specific calibration              |
| X4 Air      | One file with two lens video tracks                                    | Shares the modern multi-track layout                                             |
| X5          | One file with two lens video tracks                                    | Multiple simultaneous calibration generations; guard, dive-case, and ND states   |
| X6          | One file with two lens video tracks                                    | V6 calibration and 10-bit media paths; inspect actual bit depth and codec        |

Bullet Time, TimeShift, timelapse, HDR, high-frame-rate, webcam, single-lens,
loop, and pre-record modes can change grouping, tracks, timing, proxies, and
telemetry. Neither a universal codec nor a universal tail or calibration version
is assigned to any model by this specification.

### Layout detection and lens order

A reader SHOULD determine the recording layout as follows:

1. Read metadata fields `131` (stream type) and `79` (panorama record type).
2. Read field `80` (multi-track order) and inspect actual video tracks.
3. If a second lens belongs to another file, locate the corresponding
   `_00_`/`_10_` sibling and validate its recording identity.
4. Validate the decoded image category and dimensions before treating a single
   video frame as packed dual fisheye.
5. Use camera name and capture resolution only as fallback hints.

Track indices here are zero-based indices among video tracks, not ISO-BMFF
`track_ID` values and not necessarily global demuxer stream indices. Field `80`
value `1` identifies track 0 as stream `10`; value `2` identifies it as stream
`00`. An explicit field `80` takes precedence over the reversal hint in field
`131`. Contradictory layout declarations and actual tracks MUST be reported; a
stitcher MUST NOT invent an absent lens stream.

For split files, `_00_` is the primary input and `_10_` is the companion. When
filenames are missing these markers, both originals can be selected explicitly
using [recorded identity and offset ownership](recording-sequences.md). Primary
metadata can contain calibration needed by both lenses. Preserve both files and
their association. Pair lens samples using presentation time, accounting for
track time bases and edits; equal frame indices alone do not establish temporal
alignment.

## ISO-BMFF media structure

### Box framing

Each box begins with the following header:

| Offset | Size | Encoding              | Meaning                                             |
| -----: | ---: | --------------------- | --------------------------------------------------- |
|      0 |    4 | `u32` BE              | Total box size, including its header                |
|      4 |    4 | Four bytes            | Box type, such as `ftyp`, `moov`, `mdat`, or `inst` |
|      8 |    8 | `u64` BE, conditional | Extended total size when the first size word is `1` |

An ordinary header is eight bytes. A size word of `1` selects a sixteen-byte
header. A size word of `0` extends the box to the end of its enclosing region;
for a top-level box, that is EOF. A parser MUST validate the minimum header
length and the complete box range before reading its payload. Unknown boxes can
be skipped using their lengths. An unknown `uuid` box also carries a
sixteen-byte user type after the size/type header; its contents remain opaque
here.

Container fields are BE. ExtraInfo fields are LE where specified below. Readers
MUST switch byte order at the format boundary.

### Movie and track organization

The boxed V3 profile has the following top-level form. The media boxes need not
occur in the order shown, but `inst` is terminal and `ftyp` starts the file in
the profile accepted by the project reader. Unboxed V3 instead appends the same
ExtraInfo payload directly after the final media box, without an `inst` header.
Trailer version and camera model do not select between these two layouts.

```text
ftyp                         file type and compatible brands
moov                         movie and track descriptions
  mvhd                       movie time base
  trak                       repeated for each track
    tkhd                     track identifier and presentation geometry
    edts/elst                optional edits into the movie timeline
    mdia
      mdhd                   track time base and duration
      hdlr                   handler type: vide, soun, or another type
      minf/stbl
        stsd                 sample descriptions and codec configuration
        stts                 decoding-time deltas
        ctts                 optional composition-time offsets
        stsc                 sample-to-chunk mapping
        stsz or stz2         sample sizes
        stco or co64         absolute chunk byte offsets
        stss                 optional sync-sample table
mdat                         encoded samples; may be interleaved across tracks
other boxes                  optional padding or extensions
inst                         V3 ExtraInfo, including terminal header
EOF
```

`ftyp` begins with a four-byte major brand, a BE `u32` minor version, and zero
or more four-byte compatible brands. No single brand is required for every
recording. The box type `inst` identifies the ExtraInfo container; its bytes are
not encoded video samples.

The useful track-header fields below are relative to each box's payload, unless
explicitly stated otherwise. Full-box payloads begin with one version byte and
three flag bytes.

| Structure                    | Offset and encoding                                | Interpretation                                                           |
| ---------------------------- | -------------------------------------------------- | ------------------------------------------------------------------------ |
| `hdlr`                       | Offset 8, four bytes                               | Handler type; `vide` identifies video                                    |
| `mdhd` version 0             | Offset 12: `u32` BE; offset 16: `u32` BE           | Timescale and duration in track ticks                                    |
| `mdhd` version 1             | Offset 20: `u32` BE; offset 24: `u64` BE           | Timescale and duration in track ticks                                    |
| `stsd`                       | Offset 4: `u32` BE; entries start at offset 8      | Sample-description count and boxed sample entries                        |
| Ordinary visual sample entry | Offsets 32 and 34 from the entry's start: `u16` BE | Coded width and height                                                   |
| `stts`                       | Offset 4: `u32` BE; entries at offset 8            | Count followed by pairs of `sample_count`, `sample_delta`, both `u32` BE |

For `stts` entries `(n_i, d_i)`, total sample count is `sum(n_i)` and total
sample ticks are `sum(n_i * d_i)`. Their ratio to the track timescale determines
average frame rate; it does not prove constant frame timing. Presentation time
also includes `ctts` and applicable edit-list mapping. A zero timescale cannot
be used to convert ticks into seconds.

When present, the movie header (`mvhd`) must be unique for timestamp mapping.
The movie timescale determines the length of leading empty edits. Selecting the
first of two headers would make the presentation origin depend on box order.

A demuxer locates each sample through the chunk map and sample-size table, then
uses that sample's selected `stsd` description to decode it. Chunk offsets are
absolute file offsets. Rewriting box placement can therefore require updating
`stco`/`co64` even when encoded samples remain unchanged. Fragmented media
(`moof`/`traf`/`trun` timing and sample addressing) is outside the movie-table
profile specified here.

### Codecs, dimensions, and color

Camera-video codec values include H.264/AVC, H.265/HEVC, and MJPEG. Common
sample entries include `avc1`, `hvc1`, and `hev1`; the actual sample entry and
its codec configuration determine decoding. Codec bitstreams are carried as
opaque sample payloads at the container-parser layer.

A reader MUST inspect each track's codec, coded dimensions, pixel format, bit
depth, color properties, and time base. The two lens tracks need not have
identical headers. Metadata's intended capture/output dimensions MUST NOT
replace the coded dimensions. A 10-bit input requires a decoder and processing
path that retain that depth when lossless depth preservation is requested.

Audio, timecode, and other data tracks are optional. AAC audio and timecode can
coexist with two HEVC video tracks, but neither is a mandatory INSV component.

## ExtraInfo version compatibility

| Property         | Version 2                                 | Version 3 indexed                        | Version 3 sequential                     |
| ---------------- | ----------------------------------------- | ---------------------------------------- | ---------------------------------------- |
| Outer framing    | Raw regions appended after ordinary media | Terminal `inst` box or raw appended tail | Terminal `inst` box or raw appended tail |
| Terminal header  | 40 bytes                                  | 72 bytes                                 | 72 bytes                                 |
| Metadata         | JSON payload                              | Record `0x01`; format selects encoding   | Same record encoding as indexed V3       |
| Gyro             | Optional separate protobuf wrapper        | Record `0x03`                            | Record `0x03`                            |
| Record footers   | None                                      | Six bytes per record                     | Six bytes per record                     |
| Directory        | None                                      | Final record `(format=0, id=0)`          | None; walk record footers backward       |
| Other record IDs | No general record framing defined         | Extensible ID catalogue                  | Same catalogue                           |

V3 sequential framing is not V2 framing. A common terminal signature does not
make their preceding structures interchangeable.

### Tail detection

Let `F` be the complete file length. The final 32 bytes of both defined tail
versions are the ASCII signature:

```text
8db42d694ccc418790edff439fe026bf
```

The LE `u32` immediately before this signature is the version. A bounded reader
SHOULD read the final 40 bytes first, check the signature, then dispatch by
version. Version `3` requires at least the complete 72-byte terminal header and
a valid boxed or unboxed boundary. Version `2` uses the final 40-byte header
directly. An unknown version MUST remain unsupported; it MUST NOT be interpreted
as V3 merely because the signature matches.

If a recognized version has invalid sizes or framing, report a damaged tail of
that version. Do not retry it as another layout. Probe media validity separately
where partial inspection is required. Determine the appended-region candidate
before walking top-level media boxes, because V2 and unboxed V3 tails are not
boxes. A candidate is valid only when the complete media-box walk reaches its
boundary exactly.

## ExtraInfo version 3

### Terminal header and outer framing

The final 72 bytes are:

| Offset within terminal header | Size | Encoding     | Meaning                                                                                         |
| ----------------------------: | ---: | ------------ | ----------------------------------------------------------------------------------------------- |
|                             0 |   32 | Opaque bytes | Reserved terminal data; preserve existing values                                                |
|                            32 |    4 | `u32` LE     | ExtraInfo size `E`, including this header and excluding the enclosing box header and any prefix |
|                            36 |    4 | `u32` LE     | Version, equal to `3`                                                                           |
|                            40 |   32 | ASCII        | Common terminal signature                                                                       |

Both V3 layouts use the same record origin:

```text
payload_start    = F - E
terminal_start   = F - 72
record_region    = [payload_start, terminal_start)
```

Every subtraction and addition MUST use checked arithmetic. `E` MUST be at least
72 and no greater than `F`. A reader MUST establish one of these boundaries by
walking actual top-level media headers:

- **Boxed:** a terminal `inst` box starts at `payload_start - 8`, has an
  ordinary eight-byte header and BE size `E + 8`, and ends at EOF. In the
  observed X6 variant it starts at `payload_start - 18`, has size `E + 18` and
  contains exactly ten zero bytes between the header and the first record.
  Indexed offsets remain relative to `payload_start`. Archivers retain the
  entire wrapper. Both forms require a representable explicit box size.
- **Unboxed:** complete media boxes end exactly at `payload_start`; the bytes
  from that position to EOF are the raw ExtraInfo tail.

A media box crossing `payload_start` is invalid for this framing, even if its
payload contains an apparent trailer signature or `inst` header. A top-level
zero-size box still extends to physical EOF; a reader MUST NOT shorten it to
make a trailer candidate valid. Malformed boxes or wrappers MUST NOT trigger a
fallback that accepts their contents as an unboxed trailer. An extended-size
`inst` variant is not defined by these formulas and MUST NOT be accepted by
silently changing the payload origin.

An `inst` box ending exactly at the declared origin can precede a bare trailer
when it carries an independent payload. An empty payload or exactly ten zero
bytes at that boundary match a truncated wrapper and are rejected.

`TrailerInfo.offset` and `size` include the entire wrapper. For a boxed trailer
they are `payload_start - P` and `E + P`, where `P` is eight bytes for an
ordinary header or eighteen for the padded header. For an unboxed trailer they
are `payload_start` and `E`. `BoxInfo` lists only actual ISO-BMFF boxes.

The reserved bytes have no defined processing meaning. A new tail may zero them;
a preserving rewrite SHOULD retain them. The ASCII signature is an identifier,
not a cryptographic checksum.

### Record footer

A record is a payload of `L` bytes immediately followed by a six-byte footer:

| Offset within footer | Size | Encoding | Meaning                              |
| -------------------: | ---: | -------- | ------------------------------------ |
|                    0 |    1 | `u8`     | Record format                        |
|                    1 |    1 | `u8`     | Record ID                            |
|                    2 |    4 | `u32` LE | Payload length `L`, excluding footer |

There is no implicit record alignment. A record's physical range includes its
footer. Formats are scoped to their record ID; format `1` does not mean that
every kind of record contains protobuf.

### Indexed records

The directory is the final record before the terminal header. Its footer has
`format=0`, `id=0`, and payload length `D`. `D` MUST be a multiple of ten. An
empty directory has `D=0` and still occupies a six-byte footer.

```text
directory_footer = terminal_start - 6
directory_start  = directory_footer - D
```

Directory entries have this packed layout:

| Offset within entry | Size | Encoding | Meaning                                        |
| ------------------: | ---: | -------- | ---------------------------------------------- |
|                   0 |    1 | `u8`     | Record ID                                      |
|                   1 |    1 | `u8`     | Record format                                  |
|                   2 |    4 | `u32` LE | Record payload length `L`                      |
|                   6 |    4 | `u32` LE | Payload offset `R` relative to `payload_start` |

For each entry, compute `record_start = payload_start + R` and
`record_end = record_start + L + 6`. Require:

```text
payload_start <= record_start
record_end <= directory_start
directory_start >= payload_start
```

The footer at `record_start + L` MUST match the entry's format, ID, and length.
Reject overlapping record ranges and duplicate entries referring to the same
bytes. Repeated IDs at different, non-overlapping locations are permitted; do
not equate record ID with a globally unique key. ID `0` is reserved for
directory control and does not designate a typed media payload.

Directory order need not equal physical order or ID order. A preserving writer
SHOULD retain both the physical record order and the original directory order.
An entry containing ten zero bytes is an unused directory slot and has no
payload or record footer. Readers MUST skip it while preserving the original
directory bytes. A nonempty entry with reserved ID zero is not a typed record.
Offsets are measured from `payload_start` in either layout: the beginning of the
`inst` payload when boxed, or the beginning of the raw tail when unboxed. They
are not relative to EOF or the beginning of the file.

### Sequential records

If the footer immediately before the terminal header is not the directory marker
`(format=0, id=0)`, interpret the record region as a backward chain:

1. Set `cursor = terminal_start`.
2. Read the footer at `cursor - 6` within the record region.
3. Decode `L`, then calculate `record_start = cursor - 6 - L`.
4. Validate and retain the record. Set `cursor = record_start`.
5. Repeat until `cursor == payload_start`.

A partial footer, leftover prefix bytes, underflow, or an out-of-region record
is malformed. A header-only empty region can be represented structurally, but
has no metadata or media-processing records. Readers supporting only indexed V3
MAY reject sequential or empty tails explicitly.

### Minimal indexed-tail example

A metadata payload containing only camera name `X5` is the protobuf byte
sequence `12 02 58 35`. This example is a structural test vector, not a complete
movie or usable lens calibration:

```text
00 00 00 6a 69 6e 73 74       inst: total size 106, type "inst"
12 02 58 35                   metadata payload: field 2, length 2, "X5"
01 01 04 00 00 00             record footer: format 1, ID 1, length 4
01 01 04 00 00 00 00 00 00 00 directory entry: ID 1, format 1, length 4, offset 0
00 00 0a 00 00 00             directory footer: format 0, ID 0, length 10
[32 zero bytes]               reserved terminal bytes
62 00 00 00                   E = 98
03 00 00 00                   ExtraInfo version 3
[32 ASCII signature bytes]    8db42d694ccc418790edff439fe026bf
```

The directory begins ten bytes into the payload. The metadata record including
its footer ends exactly at that position.

## ExtraInfo version 2

V2 appends the following raw regions to the media:

```text
[ordinary media]
[optional gyro payload]
[44-byte gyro header, if gyro is present]
[JSON metadata payload]
[40-byte metadata header]
EOF
```

The final metadata header is:

| Offset | Size | Encoding | Meaning                     |
| -----: | ---: | -------- | --------------------------- |
|      0 |    4 | `u32` LE | Metadata payload length `M` |
|      4 |    4 | `u32` LE | Version, equal to `2`       |
|      8 |   32 | ASCII    | Common terminal signature   |

Compute `metadata_start = F - 40 - M`. The metadata region is
`[metadata_start, F - 40)`. Its JSON key schema is outside the typed metadata
profile below; it MUST NOT be decoded using protobuf field numbers.

When present, the 44 bytes immediately before `metadata_start` are:

| Offset within gyro header | Size | Encoding | Meaning                                                    |
| ------------------------: | ---: | -------- | ---------------------------------------------------------- |
|                         0 |    4 | `u32` LE | Gyro payload length `G`                                    |
|                         4 |    8 | Reserved | Zero in newly constructed headers; preserve existing bytes |
|                        12 |   32 | ASCII    | `9c792b1ac55c40418d36ffb0d1d16b58`                         |

Compute `gyro_start = metadata_start - 44 - G` only after checking the gyro
signature and header bounds. With gyro present, ordinary media ends at
`gyro_start`; otherwise it ends at `metadata_start`. A recognized gyro header
with an impossible length is damaged gyro data, not a usable empty gyro record.

The gyro payload is a protobuf envelope. Its field `1`, wire type `2`, contains
a gyro message with these nested fields:

| Field | Wire/type           | Meaning                                               |
| ----: | ------------------- | ----------------------------------------------------- |
|     1 | 0, protobuf `int64` | Time offset; time unit is not defined here            |
|     2 | 0, bool             | Application-state flag                                |
|     3 | 0, protobuf `int32` | Declared sample count                                 |
|     4 | 0, enum             | Camera family: `0` Nano, `1` Nano2, `2` Air, `3` Air2 |
|     7 | 2, bytes            | Encapsulated gyro samples                             |

Fields `5` and `6` have no definition in this profile. The nested sample bytes
remain opaque: their encoding is not established by the envelope. Do not pass
the complete wrapper or assume its nested bytes can be passed to a V3 flat gyro
decoder. V2 has no six-byte record footers or ten-byte directory entries.

## ExtraInfo record catalogue

The following IDs apply to V3 records. Presence is optional at the file level; a
requested operation can require particular records. **Typed** means a payload
layout is defined later in this document. **Opaque** means that only the framing
and broad purpose are defined.

| ID     | Record               | Payload definition or role                                              |
| ------ | -------------------- | ----------------------------------------------------------------------- |
| `0x00` | Directory            | Ten-byte entries; control record, not media data                        |
| `0x01` | Metadata             | Typed protobuf subset for format 1; legacy JSON is a separate encoding  |
| `0x02` | Thumbnail            | 1280×640 NV12 thumbnail in the observed X4/X4 Air/X5/X6 layouts         |
| `0x03` | Primary gyro         | Typed common or packed raw inertial samples                             |
| `0x04` | Primary exposure     | Typed timestamp/shutter pairs                                           |
| `0x05` | Extended thumbnail   | Opaque additional preview, including legacy 5.7K recordings             |
| `0x06` | Frame PTS            | Typed timestamp sequence for frame-time mapping                         |
| `0x07` | GPS                  | Opaque positioning data                                                 |
| `0x08` | GPS reception        | Opaque satellite/signal-quality samples                                 |
| `0x09` | AAA                  | 48-byte automatic exposure/ISO analysis rows on X4/X4 Air/X5/X6         |
| `0x0A` | Anchors              | Counted capture markers; X6 has a present, empty record                 |
| `0x0B` | AAA simulation       | X4/X4 Air/X5 timestamped rows, X6 counted rows, opaque ISP payload      |
| `0x0C` | Secondary exposure   | Same flat sample shape as primary exposure; second image stream         |
| `0x0D` | Magnetic             | Opaque magnetometer samples                                             |
| `0x0E` | Euler                | Opaque orientation samples                                              |
| `0x0F` | Secondary gyro       | Inertial data for a second sensor/stream; verify its own layout context |
| `0x10` | Speed                | Opaque speed-change/time-control data                                   |
| `0x11` | TBox                 | Opaque telemetry-box data                                               |
| `0x12` | Editor               | Opaque editor state                                                     |
| `0x13` | Heart rate           | Opaque heart-rate samples                                               |
| `0x14` | Forward direction    | Opaque chosen forward-view direction                                    |
| `0x15` | Up view              | Opaque chosen up direction                                              |
| `0x16` | Shell recognition    | Qualified X4/X4 Air/X5/X6 NV12 shell-recognition input images           |
| `0x17` | Position             | Opaque positional samples                                               |
| `0x18` | Timelapse quaternion | Opaque timelapse orientation                                            |
| `0x19` | Quaternion           | Opaque orientation samples                                              |
| `0x1A` | APEI                 | Opaque processing data                                                  |
| `0x1B` | Dynamic ISP          | X4 Air/X6 sized ISP blocks with opaque processing parameters            |
| `0x1C` | Static ISP           | X4 Air/X5/X6 sized ISP block with opaque processing parameters          |
| `0x1D` | AE flicker           | X4 Air/X5/X6 camera-clock timestamps and recorded state bytes           |
| `0x1E` | Vehicle info         | Opaque vehicle-specific telemetry                                       |
| `0x39` | Panorama rotation    | Descriptor label only. The payload remains opaque.                      |
| `0x3D` | Trim offsets         | Studio `TEO1` frame counts for main and proxy exposure clocks           |
| `0x80` | Time map             | Opaque edited-to-original time mapping                                  |

The [ExtraType list](insv-evidence/extra-info.json) also names records 31–42 and
48–61. The declaration for ID 57 is panorama rotation. The descriptor reserves
zero as a query for all records. Unknown IDs and formats are extension points. A
reader MAY expose their payload bytes without decoding them. A preserving writer
SHOULD retain unknown records and MUST NOT replace them with an empty or guessed
interpretation. Historical variants can assign different semantics to IDs `0x11`
and `0x12`; these records remain opaque without an identified encoding profile.

### X4 auxiliary records

Offsets below are byte offsets relative to the record. Extraction writes
descriptors alongside the original bytes. The following layouts are recognized
on the X4 recording's binary records.

| ID     | Layout and evidence                                                                                                                                                                                                                                                                                                                                             |
| ------ | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `0x02` | 40-byte v1 header with total length and little-endian width/height at 16/20, followed by NV12 luma and interleaved UV planes, stride equal to width. This recording has a 1280×640 thumbnail.                                                                                                                                                                   |
| `0x09` | 518 little-endian 48-byte AAA samples. Each includes a timestamp, two float32 exposure fields, a status word, packed luma and ISO measurements, and seven additional words. JSON Lines indexes the samples.                                                                                                                                                     |
| `0x0a` | Each group starts with a byte type and a u32 count. Types 2 and 18 carry pairs of u64 timestamps; other observed types have one timestamp per entry. The seven group headers in this recording all declare zero entries.                                                                                                                                        |
| `0x0b` | 518 rows of 258 bytes. All 518 leading u32 timestamps match the corresponding AAA rows. The remaining 254 bytes per sample are preserved as vendor simulation data.                                                                                                                                                                                             |
| `0x16` | 36-byte v1 shell-recognition header. Studio's `ExtraShellRecDataParser` reads the declared count (three here). Four complete 1664×832 NV12 images are physically present. Each has a 28-byte header, width, height and stride at 0/4/8, and a u32 payload length at 13. The fourth image is preserved. These images alone do not identify a detected accessory. |

The public
[telemetry-parser record reader](https://github.com/AdrianEddy/telemetry-parser/blob/master/src/insta360/record.rs)
provides an independent layout for AAA and anchors. Studio's
`AssetUtil::ReadRaw3ASimulationData` returns the simulation record through its
raw frame-data reader. The archive exposes the common timestamps and retains the
simulation bytes. The archive checks the qualified layout, header, dimensions
and actual bounds. Unknown forms retain their raw payloads. See
[X4 capture metadata](x4-metadata.md) for the protobuf descriptor and
[stabilization](stabilization.md) for gyro and exposure samples.

### X4 Air auxiliary records

The
[X4 Air recording](../tests/fixtures/recordings/README.md#insta360-x4-air-dual-lens-video)
has a boxed V3 trailer with 243 AAA rows, four 1664×832 NV12 shell-recognition
images, one 12,793-byte static ISP block and 43 AE flicker samples. Record
`0x0b` contains 243 simulation rows of 259 bytes. Each leading little-endian u32
timestamp matches the corresponding AAA row. Record `0x1b` contains 243 dynamic
ISP blocks of 220 bytes, each with kind 2 and variant 4. Extraction preserves
all 255 simulation bytes after each timestamp and all 209 coefficient bytes
after each ISP header without interpreting their contents.

### X5 and X6 auxiliary records

The boxed recordings extend the preceding layouts. Extraction retains every raw
record, including zero-length anchors. It publishes a layout only after
validating the recorded camera, format, lengths and the layout-specific checks
below.

| ID     | X5                                                                            | X6                                                                                                                                                                                                    |
| ------ | ----------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `0x02` | 1280×640 NV12; header word at 12 is zero.                                     | Same dimensions, stride, plane offsets and length; header word at 12 is one. Both record metadata tag 75 as YUV.                                                                                      |
| `0x09` | 86 AAA rows with 48-byte stride.                                              | 347 AAA rows with 48-byte stride.                                                                                                                                                                     |
| `0x0a` | Seven empty groups, as on X4.                                                 | Zero-byte payload with a live directory slot and matching footer.                                                                                                                                     |
| `0x0b` | 86 rows of 267 bytes. Every leading u32 timestamp equals its AAA counterpart. | 347 rows of 2048 bytes. The u32 at offset 45 advances by one throughout the record (3 through 349). It is a simulation row number. The other bytes retain their original ISP-specific representation. |
| `0x16` | Four 1664×832 NV12 images with a declared count of three.                     | Three 2048×1024 NV12 images with a declared count of three.                                                                                                                                           |
| `0x1b` | Absent.                                                                       | 347 dynamic ISP blocks, each 1344 bytes.                                                                                                                                                              |
| `0x1c` | One 12,793-byte static ISP block, variant 4.                                  | One 1000-byte static ISP block, variant 5.                                                                                                                                                            |
| `0x1d` | 21 nine-byte AE flicker samples.                                              | 347 nine-byte samples, including 340 with a nonzero state.                                                                                                                                            |

For the X6 thumbnail, matching the decoded camera panorama to its embedded
thumbnail distinguishes interleaved UV from VU and planar chroma. At 128×64 the
mean absolute difference across both chroma channels was 4.13 levels for NV12;
each alternative exceeded 9 levels. The meaning of the header word at offset 12
remains undetermined.

The static/dynamic ISP envelopes start with a kind byte (1 static, 2 dynamic),
the complete little-endian u16 block length, a u32 word at offset 3, and the u32
variant at offset 7. Unknown variants and malformed envelopes retain the raw
record. The archive describes the validated envelope and retains the coefficient
bodies byte-for-byte. Studio's ExtraInfo accessors identify these as BEISP data;
the coefficient layout and ISP algorithm are unqualified.

Studio's `VideoMetaData::ParseDeflickerBuffer` steps by nine bytes, compares a
little-endian u64 camera timestamp to the first-frame clock, and tests the byte
at offset eight. The archive identifies the camera clock in microseconds, the
raw state byte, row count and range. The packet-level state byte has no
established mapping to mains frequency in these recordings.

## Metadata record `0x01`

### Protobuf encoding

Record format `1` identifies protobuf metadata in this profile. Format `2` is
associated with legacy JSON metadata. Other values are unsupported unless an
encoding is explicitly identified; they MUST NOT be assumed to mean JSON or
protobuf. Presence of a metadata record does not require every field below.

A protobuf key is the unsigned varint `(field_number << 3) | wire_type`. Varints
store seven value bits per byte, least-significant group first, with bit 7
indicating continuation. Field numbers range from `1` to `2^29 - 1`. The
supported wire primitives are:

| Wire type | Encoding                                                                         |
| --------: | -------------------------------------------------------------------------------- |
|         0 | Unsigned varint; interpreted as integer, bool, or enum according to field        |
|         1 | Eight bytes LE; fixed64 or `f64`                                                 |
|         2 | Varint byte length followed by that many bytes; string, bytes, or nested message |
|         5 | Four bytes LE; fixed32 or `f32`                                                  |

Strings are UTF-8 without a terminator. Nested messages are length-delimited;
the outer field length bounds all nested reads. Signed protobuf `int32` values
use two's-complement varints, not ZigZag `sint32` encoding. A negative `int32`
can therefore occupy ten bytes on the wire. Unknown fields MUST remain skippable
by their actual wire type. An unexpected wire type for a known field MUST NOT be
coerced into the expected type.

The SDK retains undecodable projection and layout declarations in fields `32`,
`79`, `80` and `129` through `131`. An unexpected wire type or a value outside
the enum's integer range blocks inferred track order and panorama processing.
The same restriction applies to unrecognized EVO modes and track-order values.

### Field registry

This registry defines the metadata subset covered by this specification.
Implementation coverage is identified below. Unlisted fields remain opaque. The
[Studio field inventory](insv-evidence/extra-info.json) records the 211
top-level fields, their wire declarations, all 27 directly nested messages, 83
directly nested enums, deeper and imported definitions, and the 57 ExtraType
values. The [binary comparison](insv-evidence/metadata-sources.json) identifies
each binary and the byte offsets and SHA-256 of its descriptor. Both slices of
the Studio worker and main executable agree. The QuickLook preview and thumbnail
components carry 209 and 194 fields. The standalone and Debian CameraSDK have
210 fields, MediaSDK has 208 and InsMetaDataSDK has 140. Using any of these
subsets would lose the Studio EIS crop and exposure-trim declarations. Presence
and numeric values carry independent information. A descriptor name alone does
not establish units or decoding support. Both the unpack manifest and
photogrammetry record inventory include `record_type` when known. The numeric ID
and payload encoding remain separate.

| Field | Wire        | Meaning                                                                                                                                                      |
| ----: | ----------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------ |
|     1 | 2, string   | Camera serial number                                                                                                                                         |
|     2 | 2, string   | Camera name                                                                                                                                                  |
|     3 | 2, string   | Firmware version                                                                                                                                             |
|     5 | 2, string   | Current V1 calibration                                                                                                                                       |
|    17 | 2, string   | Original V1 calibration                                                                                                                                      |
|    19 | 2, vector   | File/image dimensions                                                                                                                                        |
|    20 | 0, `int32`  | Nominal frame rate; actual track timing takes precedence                                                                                                     |
|    24 | 0, `int64`  | First-frame camera timestamp; apply the recording's time unit                                                                                                |
|    25 | 1, `f64`    | Rolling-shutter readout in milliseconds for the recorded active image                                                                                        |
|    26 | 2, message  | Recording group information, defined below                                                                                                                   |
|    27 | 2, message  | Crop window, defined below                                                                                                                                   |
|    28 | 1, `f64`    | Gyro timestamp adjustment; interpreted as milliseconds by the project                                                                                        |
|    29 | 0, bool     | Whether gyro timestamp adjustment is declared                                                                                                                |
|    30 | 0, `u32`    | Integer timelapse interval with units declared by field 59                                                                                                   |
|    31 | 2, bytes    | Recorded IMU calibration; observed X5 layout is six little-endian f64 values followed by u64 (56 bytes); bias semantics and timestamp unit remain unverified |
|    44 | 2, vector   | Intended rendered/exported dimensions                                                                                                                        |
|    53 | 2, string   | Current V2 calibration                                                                                                                                       |
|    54 | 2, string   | Current V3 calibration                                                                                                                                       |
|    55 | 2, string   | Original V2 calibration                                                                                                                                      |
|    56 | 2, string   | Original V3 calibration                                                                                                                                      |
|    59 | 0, bool     | Field 30 uses milliseconds when true and seconds when false                                                                                                  |
|    62 | 0, bool     | Raw inertial sample layout flag                                                                                                                              |
|    64 | 0, enum     | Gyro/video presentation-time mapping strategy                                                                                                                |
|    65 | 2, message  | Inertial measurement ranges, defined below                                                                                                                   |
|    68 | 0, enum     | Selected optical/accessory state                                                                                                                             |
|    78 | 2, message  | Rational frame rate: numerator and denominator                                                                                                               |
|    79 | 0, enum     | Panorama recording organization                                                                                                                              |
|    80 | 0, enum     | Multi-track lens order                                                                                                                                       |
|   102 | 0, bool     | Presence flag for the additional resolution vector                                                                                                           |
|   103 | 2, vector   | Additional resolution vector; processing meaning unspecified                                                                                                 |
|   104 | 0, enum     | Automatic guard-detection result                                                                                                                             |
|   111 | 2, string   | Current V6 calibration                                                                                                                                       |
|   112 | 2, string   | Original V6 calibration                                                                                                                                      |
|   127 | 0, `int32`  | Milliseconds trimmed from playback duration to align unequal streams                                                                                         |
|   128 | 0, `int32`  | Full stitch blend angle in degrees                                                                                                                           |
|   129 | 0, enum     | File image/projection category                                                                                                                               |
|   130 | 0, enum     | Encoded image rotation                                                                                                                                       |
|   131 | 0, enum     | Physical stream layout                                                                                                                                       |
|   132 | 0, enum     | Video codec hint                                                                                                                                             |
|   133 | 0, `uint64` | Direct timelapse interval in milliseconds                                                                                                                    |
|   134 | 0, bool     | Pre-record capture mode                                                                                                                                      |
|   135 | 0, `uint64` | Expected bitrate in bits per second                                                                                                                          |
|   136 | 0, enum     | Capture calibration generation                                                                                                                               |
|   145 | 2, bytes    | Extension containing candidate embedded optical-profile messages; preserve raw bytes                                                                         |
|   148 | 2, vector   | Expected panorama aspect ratio; not coded pixel dimensions                                                                                                   |
|   186 | 0, enum     | Lens-accessory mapping recognized by the project                                                                                                             |
|   193 | 0, bool     | X5 P3 correction/fallback flag recognized by the project                                                                                                     |

Field `30` is a uint32 varint. A value with another wire type remains in
`unknown_fields`. A positive direct interval in field 133 takes priority.
`InsvMetadata::timelapse_duration` applies the field 59 unit marker to the
remaining interval. Positive intervals and group subtypes 2, 8 and 9 prevent
ordinary motion alignment. A subtype alone supplies no interval. Field 20 is
signed. Only positive nominal frame rates can substitute for missing sample
timing. The declaration in field 145 is outside this Studio descriptor. Embedded
profile names alone cannot establish accessory state.

For V3 processing the reader requires all copies of record 1 to agree in format,
size and payload. It compares up to 8 MiB of additional duplicate payloads.
Differences, an excessive comparison or contradictory singular identity, layout
or clock declarations set `InsvMetadata::ambiguous_metadata`. This prevents
automatic association, calibrated rendering and video-clock mapping from
depending on which record or declaration was encountered first. The index still
exposes every original record for recovery. Repeated field-145 extensions and
their children remain independent, even across a lens pair.

Firmware field 3 must be consistent across declarations to qualify a
firmware-specific mode. Conflicting values leave firmware unknown and preserve
the original fields for inspection. Duration adjustment and blend angle (fields
127 and 128) require nonnegative values that fit in a signed 32-bit integer.
Oversized values remain available as unknown fields.

`InsvMetadata::capture_details` decodes additional fields on demand. Repeated
declarations retain their order, including unknown enum codes. The original wire
fields remain available for inspection and archiving.

| Fields                     | Interpretation                                                                                                                           |
| -------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------- |
| 32                         | EVO mode, where 1 means 180 degrees and 2 means 360 degrees. Only an unambiguous 360 declaration qualifies for panoramic identification. |
| 40, 99                     | Frame count and drop-frame declaration. Actual timing and samples come from the media tables.                                            |
| 73, 74, 97                 | Capture time scale, HDR processing and HDR capture mode.                                                                                 |
| 78, 195, 196               | Declared, original and final positive rational rates. Track sample timestamps determine presentation order.                              |
| 107, 157                   | Recorded AI switch and separate stitching recommendation. Recommendation 1 is AI 2.                                                      |
| 109                        | EV, white balance, ISO and shutter. The X5 negative-infinity shutter is flagged and retained in the raw payload.                         |
| 118, 120–121, 123–124, 126 | Underwater mode, audio track count and repeated settings, low-power and low-light modes, and lens module when declared.                  |
| 149–152                    | MCTF, timelapse storage, direction lock and dewarp declarations.                                                                         |
| 154, 155                   | Unsigned trim boundaries. These values do not establish an exposure-clock origin.                                                        |
| 156, 161–164               | Purple-fringe processing, EV map, unsigned AE state, sharpening and flicker.                                                             |
| 187, 192                   | Accessory offset and individual camera, dual and refined calibration strings.                                                            |
| 197, 206                   | V8 offset and ordered pairs of signed version and offset string. These declarations never substitute for a qualified projection.         |
| 203, 204                   | Main and optional video depths. Codes 1 through 4 denote 8, 10, 12 and 16 bits.                                                          |
| 205                        | BT.709, Display P3, BT.2020 HLG or Dolby Vision 8.4. Any HLG or Dolby declaration blocks SDR stitching and restoration.                  |
| 212                        | Shooting parameters include contrast, saturation, sharpness, metering, focus, FOVC, LUT name, capture color mode and LUT level.          |
| 213                        | Still and hero-offset thumbnail quaternions in w,x,y,z order and thumbnail timestamp.                                                    |
| 215, 221                   | Variable-frame-rate marker and small thumbnail encoding. Both thumbnail enums include HEVC.                                              |
| 222                        | Electronic stabilization crop with float height, width and shifts plus a validity flag. Sensor geometry uses field 27 independently.     |

### Layout and processing enums

All values are decimal. Unlisted numeric values remain unknown values of their
respective enum; they MUST NOT select the first known variant by default.

| Field | Values                                                                                                                                           |
| ----: | ------------------------------------------------------------------------------------------------------------------------------------------------ |
|    64 | `0` unknown; `1` decoder timing with first-frame timestamp; `2` mapping carried by exposure data                                                 |
|    79 | `0` unknown; `1` split-file panorama; `2` multi-track panorama                                                                                   |
|    80 | `0` unknown; `1` track 0 is stream `10`; `2` track 0 is stream `00`                                                                              |
|   129 | `0` unknown; `1` plane; `2` double-fisheye panorama; `3` fisheye; `4` wide angle; `5` double-half-fisheye panorama; `6` equirectangular panorama |
|   130 | `0` unknown; `1` 0 degrees; `2` 90 degrees; `3` 180 degrees; `4` 270 degrees                                                                     |
|   131 | `0` unknown; `1` single-stream file; `2` two streams in separate files; `3` two tracks in one file; `4` two tracks in reversed order             |
|   132 | `0` unknown; `1` H.264; `2` H.265; `3` MJPEG; `4` H.264 intra; `5` H.265 intra                                                                   |
|   136 | `0` unknown, `1` V1, `2` V2, `3` V3, `4` V6, `5` V8                                                                                              |

Field 136 enumerates capture generations. The numeric projection value in an
offset string uses a separate numbering scheme. Field 132 now follows the wire
enum above. Decoder selection uses the actual video track.

Fields exposed by an API as `videoTrackCount` and `reverseVideoTrackOrder` can
be derived from actual tracks and fields `80`/`131`; they are not additional
protobuf fields assigned by this table.

### Optical/accessory enums

These values specify capture state; they do not contain the optical calibration
needed to render that state.

| Field 68 value | Optical state                               |
| -------------: | ------------------------------------------- |
|              0 | Common/bare configuration                   |
|              1 | Spherical protector                         |
|              2 | Dive case underwater                        |
|              3 | 2023 dive case underwater                   |
|              4 | X4 plastic lens guard                       |
|              5 | X4 glass lens guard                         |
|              6 | Automatic; interpret guard-detection result |
|              7 | ND16                                        |
|              8 | ND32                                        |
|              9 | ND64                                        |
|             10 | Dive Case Pro underwater                    |
|             11 | Dive Case Pro above water                   |
|             12 | ND128                                       |
|             13 | Filter joystick                             |
|             14 | G01 protector                               |

| Field | Values                                                                                                                                                                                                                                                    |
| ----: | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
|   104 | `0` unknown; `1` plastic; `2` glass; `3` off; `4` averaged plastic/glass; `5` ND16; `6` ND32; `7` ND64; `8` ND128                                                                                                                                         |
|   186 | `0` unknown; `1` standard; `2` black-mist filter; `3` wide-angle lens; `4` adjustable macro; `5` anamorphic; `6` star filter; `7` ND filter; `8` micro lens; `9` 5 cm micro lens; `10` 11.6 cm micro lens; `11` 21.5 cm micro lens; `12` 38 cm micro lens |

The [lens accessory enum](insv-evidence/extra-info.json) includes codes 13–31.
In particular, codes 16, 17 and 18 identify ND16, ND32 and ND64. Code 21
identifies a diving housing. These codes have a different numbering scheme from
field 68. Camera identity is part of accessory interpretation. The same numeric
lens ID can have different camera-family meanings. A missing or unsupported
accessory conversion MUST NOT silently use bare-air calibration.

### Nested crop and inertial configuration

Field `27` contains this crop message. All six fields use wire type `0`:

| Nested field | Type             | Meaning                                          |
| -----------: | ---------------- | ------------------------------------------------ |
|            1 | `u32`            | Source/sensor width                              |
|            2 | `u32`            | Source/sensor height                             |
|            3 | `u32`            | Destination/encoded width                        |
|            4 | `u32`            | Destination/encoded height                       |
|            5 | Protobuf `int32` | Signed horizontal crop offset; absent means zero |
|            6 | Protobuf `int32` | Signed vertical crop offset; absent means zero   |

All four dimensions must be present and positive for a usable crop. A negative
crop offset is a signed coordinate, not an enormous unsigned pixel position.
Keep the crop's source and destination geometry separate from each track's coded
dimensions until their relationship has been validated.

Field `65` contains two wire-0 `u32` fields: nested field `1` is the positive
accelerometer full-scale range in g, and nested field `2` is the positive
gyroscope full-scale range in degrees per second. These ranges scale packed raw
samples without changing the sample stride.

The crop and range parsers check the declared integer widths before narrowing
and require repeated values for a component to agree. A malformed message
remains available in the original wire fields. Raw motion decoding can apply its
standalone default scale only when field 65 is absent. A malformed field 65
prevents using the raw samples. File-backed stabilization requires an explicit
valid scale.

### Dimensions, frame rate, and grouping

Vector fields `19`, `44`, `103`, and `148` contain nested wire-0 protobuf
`int32` fields `1` (X/width) and `2` (Y/height). Validate positive dimensions or
ratio components before using them. The additional field-103 vector has no
defined priority over actual sample-entry dimensions. Field `148` is a
width/height ratio and MUST NOT be interpreted as a pixel size.

Field `78` contains wire-0 `u32` fields `1` (numerator) and `2` (denominator). A
denominator of zero is invalid for division. Rational frame rate can preserve
rates such as `30000/1001`; integer nominal frame rate cannot express that ratio
exactly. Track timestamps still determine sample presentation time.

Field `26` contains a recording-group message:

| Nested field | Wire/type | Meaning                                                    |
| -----------: | --------- | ---------------------------------------------------------- |
|            1 | 0, enum   | Capture/group type                                         |
|            2 | 0, `u32`  | Index within the group; numbering origin is not fixed here |
|            3 | 2, string | Group identity                                             |
|            4 | 0, `u32`  | Declared total group members                               |

Group-type values are `0` normal video, `1` Bullet Time, `2` timelapse video,
`3` normal photo, `4` HDR photo, `5` interval photo, `6` HDR video, `7` burst
photo, `8` static timelapse video, `9` TimeShift, `10` AEB night photo, `11`
super-normal video, `12` loop recording, `13` Starlapse photo, `14` panorama
photo, `15` FPV video, `16` movie video, `17` slow-motion video, `18` selfie
video, `19` PureShot Plus photo, `20` Pure video, `21` Starlapse video, `22`
Startrail photo, `23` dashcam video, and `24` virtual-PTZ video. Photo values
share the metadata namespace; they do not make still-image payloads part of this
INSV video specification. Unlisted values remain unknown.

The [Studio descriptor](insv-evidence/extra-info.json) lists the complete
`SubMediaType` enum through 36, including ordinary video (25), IEV video (27),
concert (33), dual scene (34) and portrait video (36). The parser retains the
raw group subtype in `RecordingGroup::capture_type`. Dimension vectors and
rational frame rates remain available through `capture_details()`.

## Lens calibration encoding

### String grammar and generation selection

A calibration offset is an underscore-delimited ASCII numeric string. It is not
a byte offset. Token 0 is the lens count; the two-lens profile requires `2`.
Each subsequent token is a finite decimal number. Integer-valued fields must
represent nonnegative `u32` values exactly; dimensions must also be positive.
Readers may trim surrounding whitespace and NULs but MUST NOT discard tokens
inside the string.

| Generation | Total tokens for two lenses | Tokens per lens | Trailing global tokens     | Projection family                                  |
| ---------- | --------------------------: | --------------: | -------------------------- | -------------------------------------------------- |
| V1         |                          16 |               6 | Width, height, packed word | Polynomial pinhole V1                              |
| V2         |                          34 |              16 | Packed word                | Polynomial pinhole V2                              |
| V3         |                          40 |              19 | Packed word                | Unified omnidirectional radial/tangential          |
| V6         |                          56 |              27 | Packed word                | Extended unified omnidirectional radial/tangential |

The token sequence is always:

```text
lens_count _ [lens 0 values] _ [lens 1 values] _ [global values]
```

Current calibration can already incorporate an optical accessory. Original
calibration is the factory copy. A processor MUST make that choice explicit and
MUST NOT substitute current for original, or original for current, when the
requested form is absent. Several generations can coexist in either form.

The project prefers V6, V3, V2, then V1 within the requested form. This is a
selection policy, not a statement that later camera models contain only later
calibration generations. A supported token count alone is insufficient: validate
the packed generation, lens identifiers, finite values, and geometry.

### Ordered lens fields

The following lists give the exact order within each lens block. Indices are
relative to the start of that block.

| Generation | Ordered fields                                                                                                          |
| ---------- | ----------------------------------------------------------------------------------------------------------------------- |
| V1         | `radius, cx, cy, a, b, c`                                                                                               |
| V2         | `radius, cx, cy, a, b, c, tx, ty, tz, c0, c1, c2, c3, width, height, lens_type`                                         |
| V3         | `xi, fx, fy, cx, cy, a, b, c, tx, ty, tz, k1, k2, k3, p1, p2, width, height, lens_type`                                 |
| V6         | `xi, fx, fy, cx, cy, a, b, c, tx, ty, tz, k1, k2, k3, k4, k5, p1, p2, p3, p4, s1, s2, s3, s4, width, height, lens_type` |

`cx, cy` are principal-point coordinates and `fx, fy` are focal scales in the
calibration canvas. `radius` supplies the common focal scale in the project's
V1/V2 representation. `a, b, c` are angles in degrees, listed in recorded order.
`tx, ty, tz` are translation values whose physical unit is not established by
this profile; preserve them without assuming metres or pixels. `xi` is the
unified-camera model parameter. Focal scales `fx` and `fy`, or `radius` for
V1/V2, MUST be strictly positive. The distortion coefficients MUST remain in
their native order.

V1 shares global width, height, and lens type across both lens blocks. V2/V3/V6
carry width, height, and lens type in each block; the project requires matching
canvas dimensions and matching lens types for optical-setup resolution across
the two lenses. The calibration canvas is the geometry for the two lens views
and must be related to packed or separate decoded images before sampling pixels.

V3 has three radial and two tangential coefficients. V6 has five radial
coefficients, four tangential coefficients, and four thin-prism coefficients.
Treating V6 as a three-coefficient pinhole model loses defined parameters and
changes the lens projection. V2's four polynomial coefficients have their own
model-specific interpretation and MUST NOT be relabeled as V3 coefficients.

### Packed word

The last token is interpreted as a `u32`:

```text
V1:
  require packed >> 16 == 0
  lens_type = packed & 0xff
  flags     = packed & 0xff00

V2, V3, V6:
  generation = packed >> 16
  flags      = packed & 0xffff
```

For V2/V3/V6, the high sixteen bits MUST equal `2`, `3`, or `6`, respectively.
Bits 8–15 encode the lens version used for
[gyro selection](studio-reference.md#selecting-the-source-offset). Other low
flags are preserved without assigning unspecified meanings. For example,
`0x00060400` identifies V6 with flags `0x0400`; it does not identify the camera
as X6. In V1, `0x0471` encodes lens type `113` and flags `0x0400`.

### Orientation and optical setup

For all four dual-lens layouts, [Studio](studio-projection.md) builds a mount
for each record using its own angles. With column vectors and angles in degrees,
the rightmost rotation acts first.

```text
R(a, b, c) = Ry(b + 90°) * Rz(a) * Rx(c)
mount[0] = R(a0, b0, c0) * Rz(180°)
mount[1] = R(a1, b1, c1)
```

The SDK maps a body direction `(x, y, z)` to Studio's `(-x, y, -z)` before
applying the mount. The stored body-to-camera orientation for either slot is
therefore `mount[slot] * Ry(180°)`. Camera-local positive Z is the optical axis.
The body basis conversion belongs to the SDK renderer. Gyro axes require
separate camera-specific treatment.

Lens IDs are camera-scoped. For the X5 profile, examples include `113` for bare
air, `114` for bare underwater, `117` for the invisible dive case underwater,
and `118` for that case above water. A numeric ID without the corresponding
camera/optical interpretation does not supply a usable projection.

Field `128` supplies a full stitch blend angle in degrees. The project treats
zero as unspecified. A nonzero angle must lie within 180–360 degrees and not
exceed the resolved lens field of view. Exactly 180 degrees means zero angular
overlap and requires a finite hard seam. An accessory conversion can invalidate
the old blend-angle override.

### Embedded optical-profile messages

The X5 recording carries nine fields outside the Studio ExtraMetadata schema,
137–140 and 143–147. Field 145 contains several groups of profile descriptors.
`InsvMetadata::profile_extensions` preserves each complete payload, including
unknown groups, and `profile_entries()` enumerates length-delimited children in
wire order. Identify a child by extension index and ordinal. Group and name
describe the child, but can repeat.

The X5 fixture includes six group-1 polynomials, six group-2 single doubles and
three group-3 classifier codes. The scalar is 200 for bare, 195 for three guard
names and 190 for both dive names. Its physical meaning remains unverified. The
scalar stays available for inspection without changing render geometry.
`profiles` retains the sorted unique-name view of recognized group-1 and group-3
entries. The existing calibrated descriptor parser accepts the following shapes.

| Nested field | Polynomial profile               | Classifier profile          |
| -----------: | -------------------------------- | --------------------------- |
|            1 | Wire 2: UTF-8 profile name       | Wire 2: UTF-8 profile name  |
|            2 | Six repeated wire-1 `f64` values | One wire-0 unsigned integer |

Do not combine classifier and polynomial values in one interpreted descriptor.
The six finite coefficients are ordered constant term first:

```text
physical_radius(theta_degrees) = c0 + c1*theta + c2*theta^2
                              + c3*theta^3 + c4*theta^4 + c5*theta^5
```

This polynomial has maximum degree five. Its independent variable is angle in
degrees, not radians. Classifier-only profiles cannot supply this curve. Packed
wire-2 coefficient arrays are outside the typed descriptor profile above.

Recognized names include `bare`, `BareUnderwater`, `ProtectorA`, `ProtectorS`,
`ProtectorAS`, `InvisibleDiveWater`, `InvisibleDiveAir`, `ND16`, `ND32`, `ND64`,
`invisibleDive`, `heat_bare`, and `heat_protector`. The mere presence of a name
does not prove that the accessory was installed; explicit recorded capture state
or a deliberate caller selection determines the requested setup.

The project can convert supported X5 V6 calibration to bare air, dive-case
water, or dive-case air using registered native lens-ID curves. Named metadata
profiles are preserved for inspection and do not override those curves. Other
configurations require an already suitable calibration or an explicit
unsupported result. A parsed profile is not sufficient evidence that every
conversion is implemented.

## Telemetry payloads and time domains

Probe counts sum complete rows across format-zero gyro and exposure records with
identifiable layouts. Motion preparation still requires unique channels. The
inventory alone cannot establish a continuous or unambiguous clock.

### Common inertial samples

In the common V3 gyro profile, record `0x03` contains repeated 56-byte samples:

| Sample offset |   Size | Encoding | Meaning                          |
| ------------: | -----: | -------- | -------------------------------- |
|             0 |      8 | `i64` LE | Camera timestamp in milliseconds |
|     8, 16, 24 | 8 each | `f64` LE | Acceleration X, Y, Z             |
|    32, 40, 48 | 8 each | `f64` LE | Angular velocity X, Y, Z         |

All floating-point values must be finite. The project passes common axis values
through and interprets angular velocity as radians per second. Do not rescale
common values using the raw-sample full-scale ranges. Acceleration normalization
and camera-axis conventions must be established for a profile before using these
values for gravity estimation.

### Packed raw inertial samples

With field `62` true, record `0x03` uses repeated 20-byte samples:

| Sample offset |   Size | Encoding | Meaning                          |
| ------------: | -----: | -------- | -------------------------------- |
|             0 |      8 | `i64` LE | Camera timestamp in microseconds |
|     8, 10, 12 | 2 each | `u16` LE | Acceleration X, Y, Z             |
|    14, 16, 18 | 2 each | `u16` LE | Angular velocity X, Y, Z         |

Axes use offset-binary encoding centered at `32768`. They are not signed 16-bit
two's-complement values. Let `A` be the accelerometer range in g and `G` the
gyro range in degrees per second:

```text
acceleration_g = (raw_accel - 32768) * A / 32768
angular_rate_rad_per_s = (raw_gyro - 32768) * G / 32768 * pi / 180
```

Subtract in a signed or floating-point type. Use field `65` ranges when valid.
The project's missing-range defaults are `A=8` and `G=2000`; those defaults are
implementation choices, not ranges required of every camera.

A typed decoder MUST choose the sample layout from the raw flag and the
identified recording profile. Payload divisibility alone is ambiguous because
some lengths are divisible by both 20 and 56. Reject a payload not divisible by
the selected stride. Secondary gyro record `0x0F` needs its own sensor and
timing context before it can use either interpretation.

### Exposure samples

Records `0x04` and `0x0C` contain repeated 16-byte samples in the flat V3
profile:

| Sample offset | Size | Encoding | Meaning                     |
| ------------: | ---: | -------- | --------------------------- |
|             0 |    8 | `i64` LE | Camera timestamp            |
|             8 |    8 | `f64` LE | Shutter duration in seconds |

Shutter duration must be finite, nonnegative, and representable in the output
time type. Primary and secondary exposure records refer to different image
streams. Do not substitute one for the other solely because they share a stride.

For the project's raw profile, exposure timestamps are microseconds; for its
common profile, they are milliseconds. The shutter value remains seconds in both
profiles. General exposure-to-video mapping can require additional mapping data;
the timestamp/shutter pair alone does not implement field-64 strategy `2`.

### Trim exposure offsets

Exposure-file mapping reads record `0x3D`. Its format-0 version-1 payload has a
28-byte prefix. All integer fields are little-endian.

| Byte offset |   Size | Meaning                                                                 |
| ----------: | -----: | ----------------------------------------------------------------------- |
|           0 |      4 | ASCII `TEO1`                                                            |
|           4 |      2 | Unsigned version                                                        |
|           6 |      2 | Unsigned presence mask                                                  |
|       8, 12 | 4 each | Signed frame offsets for `0x04` and `0x0C`, mask bits 0 and 1           |
|      16, 20 | 4 each | Signed frame offsets for proxy channels `0x34` and `0x36`, bits 2 and 3 |
|          24 |      4 | Preserved, meaning unconfirmed                                          |

A nonnegative offset with its bit set advances the corresponding base exposure
index. See
[exposure alignment](stabilization.md#aligning-exposure-indexed-recordings) for
compaction, nearest-sample ties, trimming and coverage.

### Frame timestamps, GPS, and edited time

Frame-PTS record `0x06` contains consecutive LE `i64` values without per-value
footers. Its payload length must be divisible by eight. A value identifies a
frame's camera time; the applicable millisecond/microsecond mode must be known
before interpreting it. Timelapse and TimeShift can require this mapping instead
of extrapolating capture time from the encoded frame rate.

GPS and reception records are optional. Their logical data can include time,
validity, latitude/longitude, hemispheres, speed, course, altitude, and
reception quality. A complete packed GPS byte schema is outside this
specification. Readers MUST NOT infer that schema from a host-language
structure's field order or padding. Preserve the raw records when not decoded.

Time-map records describe relationships between edited/jump-cut time and
original capture time. Speed records can modify that relationship piecewise.
Their binary entry layouts are opaque here. Processing that depends on those
mappings must supply a supported decoder or reject the operation; it cannot
assume an identity time map after editing.

### Project timestamp normalization

The following formulas describe the current typed decoders, not a universal
clock rule for every INSV record. Let `T` be a sample's camera timestamp, `B`
the first-frame timestamp from field `24`, and `k=1` for raw microseconds or
`k=1000` for common milliseconds. When `B` is absent, the decoders use the first
record sample's timestamp as the base.

```text
exposure_relative_us = k * (T - B)
gyro_relative_us     = k * (T - B) - round(1000 * adjustment_ms)
```

A positive gyro adjustment moves the gyro sample earlier on the video timeline.
Field 29 set to true requires a finite field-28 value. False disables the
adjustment. An absent flag permits only a zero or missing adjustment. Direct
aligned decoding and stabilization reject ambiguous adjustments. The archive
keeps original rows with no aligned gyro time in that case. The direct decoder
omits samples before time zero. Retained samples must have strictly increasing
timestamps and fit an unsigned 64-bit microsecond duration. Use wider checked
intermediate arithmetic to avoid signed overflow.

Motion decoding requires the raw flag to be present. Exposure decoding currently
uses milliseconds if the flag is absent. The base-time fallback provides a
relative series but cannot establish absolute alignment between independently
based records. Both aligned decoders require an unambiguous real-time clock.
Camera-clock exposure decoding remains available when the timestamp unit is
known, including on retimed recordings.

Field `64` values absent, `0`, and `1` use this first-frame-based motion path in
the project. Value `2`, and unknown nonzero strategies, produce an unsupported
capability error. Rolling-shutter value `25`, track presentation times, camera
clock timestamps, frame maps, and edited times remain distinct domains; never
apply one global unit to every integer timestamp in the file.

## File naming, recording sets, and proxies

The conventional filename grammar is:

```text
<prefix>_<YYYYMMDD>_<HHMMSS>_<direction><role>_<sequence>.<extension>
```

| Component     | Interpretation                                                     |
| ------------- | ------------------------------------------------------------------ |
| Prefix        | Media kind, commonly `VID` for main video or `LRV` for a proxy     |
| Date/time     | Capture-name timestamp; not reliable evidence of camera generation |
| Direction `0` | Lens facing away from the screen                                   |
| Direction `1` | Screen/selfie-side lens                                            |
| Role `0`      | Main/original file                                                 |
| Role `1`      | Low-resolution proxy                                               |
| Sequence      | Recording/segment sequence identifier                              |

`_00_` and `_10_` identify the conventional split-file main pair. `_01_` or
`_11_` can identify an associated proxy. A multi-track file may still have
`_00_` in its filename even though both lenses are inside it. Names are
discovery hints; the metadata and actual media structure remain authoritative.

An LRV is a video proxy, not a metadata sidecar and not the second
full-resolution lens input. Its creation is mode-dependent. Applications MUST
tolerate a missing proxy and MUST NOT replace a missing main lens with the proxy
silently.

Long captures may have several continuation segments. Validate the sequence and
available grouping metadata for each segment, and preserve lens pairing within
each segment. Names with matching timestamps alone do not prove membership.
Renaming or moving a file requires maintaining an explicit association if the
conventional sibling-name lookup can no longer find it.

## Processing and preservation requirements

### Required data by operation

| Operation                          | Minimum relevant data                                                                    |
| ---------------------------------- | ---------------------------------------------------------------------------------------- |
| Generic playback                   | Valid media tracks and supported codec                                                   |
| Lens-track extraction              | Track selection and valid media sample tables                                            |
| Two-lens stitching                 | Both lens views, time alignment, track/file order, usable calibration, and optical setup |
| Gyro stabilization                 | Qualified source lens, IMU convention, projector mounting and video-to-exposure mapping  |
| Rolling-shutter correction         | Readout interpretation and synchronized motion beyond frame-level orientation            |
| Timelapse or edited-time telemetry | Applicable frame/source-time mapping and supported time-control records                  |
| Lossless tail preservation         | Original bytes for all recognized and unrecognized tail material                         |

A full-sphere equirectangular output normally has a 2:1 aspect ratio. Decoding a
packed frame or extracting one fisheye track does not produce that panorama.
Stitching projects calibrated lens views into a common sphere, resolves optical
validity and overlap, and blends corresponding imagery. The file structure does
not prescribe one stabilization, seam-blending, or optical-flow algorithm.

### Rewriting and remuxing

A preserving rewrite MUST retain unknown boxes, records, enum values, protobuf
fields, and reserved bytes unless the caller explicitly requests their removal.
Keeping only parsed semantic fields is insufficient for byte-exact preservation.
The recording-set association and primary calibration must also survive.

When changing the media or tail, recalculate every affected length, pointer, and
time mapping. This includes BMFF chunk offsets when sample placement changes, V3
directory offsets relative to the new payload origin, record lengths, ExtraInfo
size, and `inst` size when a wrapper is present. If trimming or retiming changes
camera-to-video alignment, copying the old tail unchanged does not restore that
alignment. A pure relocation that leaves relative record positions unchanged
does not require changing their relative directory offsets.

Work on a copy when rewriting originals. A generic media remux normally does not
preserve the full tail contract. The project currently provides inspection and
payload reads, not a complete INSV tail-writing API.

### Inspection commands

These commands inspect the media portion without renaming the file:

```sh
ffprobe -v error \
  -show_entries format=format_name,duration,bit_rate \
  -show_entries stream=index,codec_type,codec_name,codec_tag_string,width,height,r_frame_rate,time_base \
  -of json recording.insv
```

For a two-video-track recording, the following extract encoded lens media:

```sh
ffmpeg -i recording.insv -map 0:v:0 -c copy lens-0.mp4
ffmpeg -i recording.insv -map 0:v:1 -c copy lens-1.mp4
```

The outputs are unstitched lens tracks. These commands do not transfer the full
ExtraInfo tail to the resulting MP4 files.

## Validation requirements

A conforming reader for a declared profile MUST:

- Validate all byte ranges with checked arithmetic before reading or allocating.
- Bound every box by its parent, handle ordinary and extended headers, and
  account for size-to-end semantics without swallowing a required terminal box.
- Verify tail signature, version, length, and outer framing together.
- For indexed V3, check both directory-marker bytes, directory divisibility,
  payload origin, record bounds before the directory, matching footers, and
  non-overlapping record ranges.
- For sequential V3, consume the complete record region without partial footers
  or leftover bytes.
- For V2, distinguish absent gyro from a recognized but damaged gyro wrapper.
- Bound record counts, payload sizes, protobuf field counts, recursion depth,
  and sample counts before allocating.
- Decode each metadata field according to its incoming wire type and preserve
  unsupported values without inventing defaults that change interpretation.
- Validate calibration token counts, generation bits, finite values, dimensions,
  and camera-specific lens semantics before rendering.
- Validate each typed telemetry payload's stride, numerical values, units, and
  time ordering before interpolation.
- Reject requested processing that lacks required lens, calibration, timing, or
  supported opaque-record interpretation.

Unknown extensions are different from malformed known structures. An inspection
interface SHOULD distinguish playable media with unsupported or damaged
ExtraInfo from a completely invalid media container. A processor must also
separate readable metadata from a recording that it can actually stitch.

## Current project implementation support

This section records the present behavior of `insta360-rs`; it does not weaken
the format requirements above. Structural inspection, typed payload decoding,
and end-to-end media export are separate support levels.

| Capability                                     | Current support                                                                                                                                                 |
| ---------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Input discovery                                | One or two existing files; conventional `_00_`/`_10_` pairing; primary ordered first                                                                            |
| Camera identification                          | ONE, ONE R/RS 360, ONE X, ONE X2, X3, X4, X4 Air, X5, X6 and registered aliases. Other named cameras may be inspection-only                                     |
| V3 indexed inspection                          | Boxed and unboxed tails supported within parser limits, including empty directories and record regions                                                          |
| V3 sequential inspection                       | Boxed and unboxed backward-chain parsing supported, including empty/header-only tails                                                                           |
| Genuine V2 tail                                | Bounded JSON and gyro range inspection. Extraction preserves the original payloads.                                                                             |
| JSON metadata                                  | V2 and V3 metadata format 2 are inspected independently of the protobuf schema.                                                                                 |
| Protobuf metadata                              | Typed subset plus top-level unknown values; some known encodings remain undecoded                                                                               |
| Media-header inspection                        | Video handlers, first visual sample description, track duration, average frame timing                                                                           |
| Complete BMFF demuxing                         | Delegated to the media decoding path; the bounded inspector is not a sample-table validator                                                                     |
| Calibration parsing                            | Two-lens V1, V2, V3, V6                                                                                                                                         |
| CPU/GPU projection                             | V1, V2, V3, V6 subject to registered lens geometry and valid model normalization                                                                                |
| Accessory conversion                           | Verified V6 routes for X5, X4, X4 Air supplier lenses and X6; X5 standard and Pro routes use native lens-ID curves; see [housing contracts](housings.md)        |
| Primary gyro                                   | Common and packed raw V3 samples; explicit raw flag required                                                                                                    |
| Exposure                                       | V3 primary and secondary clocks with signature-qualified trim offsets                                                                                           |
| Frame PTS, GPS, secondary IMU, other telemetry | Raw record access; no complete typed processing path                                                                                                            |
| Calibrated panorama image/video export         | Registered V1/V2/V3/V6 calibration with validated dual-track, two-file or metadata-proven packed panoramas; see the housing catalog and decoded-layout contract |
| Stabilization                                  | Compact-raw IMU, gravity fusion and exposure/PTS alignment. Readout uses recorded timing, orientation and crop                                                  |
| Audio in video export                          | Optional AAC/ALAC packet copy preserving video-relative timing, with complete-packet cuts                                                                       |
| Tail rewriting                                 | No complete preserving writer                                                                                                                                   |

The shared X6 recording exercises two limited-range 10-bit BT.709 lens tracks.
Native access retains the source bit depth. Stitched HEVC export supports
[10-bit SDR output](sequence-stitching.md#video-precision) with a compatible
Main 10 encoder and can copy the original AAC. Other camera and recording modes
require their own capture evidence.

### Component extraction and direct stream access

With the `media` feature, the `extract` API and CLI preserve every demuxed
stream as original encoded packets with timing, codec configuration, side data,
and metadata. Video/audio also receive playable container copies where
supported. These copies use remuxing without re-encoding. Non-media boxes,
complete raw ExtraInfo tails, repeated and unknown records, thumbnails, and
calibration material are extracted into indexed files with a JSON manifest.
Unused bytes inside `mdat` are not a component of the extraction.

Extraction shares the V2 metadata and gyro length checks and the V3 boundary
detection with inspection and presentation-timestamp parsing. Boxed and unboxed
V3 support includes sequential and empty indexed tails. Extraction retains its
record-preservation behavior and reports malformed or unsupported
interpretations while preserving bounded raw bytes. The bounded `InsvReader`
limitations below still apply to that separate inspection API.

`MediaSource` and `MediaStream` provide file-backed stream selection, encoded
packet readers, and seekable video-frame decoding without creating intermediate
files. They do not require camera-specific calibration. Packet access preserves
encoded bit depth; decoded RGB24 frames are explicitly an 8-bit unstitched
representation. Direct stream readers and component extraction do not perform
calibrated panorama rendering.

### Parser limits

These are resource limits of the current implementation, not maximum sizes of
the INSV format:

| Resource                                     |                                       Limit |
| -------------------------------------------- | ------------------------------------------: |
| Boxes per parsed level                       |                                       4,096 |
| Directory payload                            |                                       1 MiB |
| Nonzero indexed records / sequential records |                                         256 |
| Metadata payload                             |                                       8 MiB |
| Individual payload read                      |             Caller limit, capped at 512 MiB |
| Protobuf fields per parsed message           |                                      65,536 |
| `stts` entries used for average frame rate   | 4,096; larger tables suppress computed rate |
| Calibration string                           |                                65,536 bytes |
| Typed optical-profile descriptor             |                                 4,096 bytes |
| Motion samples                               |                                   5,000,000 |
| Exposure samples                             |                                  10,000,000 |
| Gyro payload loaded by media export          |                                     128 MiB |

### Conformance gaps and maintenance boundaries

The bounded inspector requires `ftyp` first and a validated V2 or V3 tail. V2
reports zero indexed records and exposes the optional gyro envelope byte range
in `v2_gyro`. Both V2 and V3 format-2 JSON are available in `json_metadata`.
Extraction retains the original JSON bytes. No legacy camera or motion mapping
is inferred from JSON keys. The presentation-timestamp API also accepts ordinary
MP4 inputs without an Insta360 trailer. Actual inspected video-track count
supersedes the count inferred from metadata.

V3 format 1 uses the protobuf reader. Unsupported trailer versions or metadata
encodings return `MissingCapability`. Indexed records and their footers must end
before the directory payload, with no overlapping or duplicate ranges. Both
directory-marker bytes are checked, empty tails and directories are supported,
and sequential parsing must consume the complete record region. Signed
first-frame timestamps preserve protobuf `int64` values. These checks use
bounded descriptors and reads, without scanning media payloads. Tests include
generated boxed and unboxed fixtures, readers that reject media payload reads,
nested-container mutations, and independently constructed malformed directory
and sequential-record layouts.

The current reader also has the following limitations relevant to maintenance:

- Ordinary inspection reads the first sample description per video track. The
  explicit presentation-timestamp reader validates bounded `stts`/`ctts` tables
  and simple edit origins; full chunk/fragment demuxing remains FFmpeg's job.
- Returned records are sorted by ID. Parsed unknown protobuf values retain
  content but do not preserve original varint encoding, wrapper bytes, or every
  nested unknown field. Inspection results cannot reconstruct the original tail
  byte-for-byte.
- The media pipeline normalizes X5 primary compact-raw IMU and uses primary/
  secondary exposures with actual BMFF presentation timestamps for tag-64
  mode 2. It applies gravity fusion and supported sensor readout correction.
  Arbitrary edited-time maps, secondary IMU fusion, and other camera mounting
  profiles remain unsupported. See [stabilization](stabilization.md) for
  implementation choices, static evidence, and physical limits.

Known structures with missing typed support remain valid format extensions or
implementation gaps. They must not be relabeled as malformed solely because the
current processing pipeline cannot consume them.
