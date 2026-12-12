# Real camera recordings

Store shared INSV samples here using camera names:

```text
tests/fixtures/recordings/x4.insv
tests/fixtures/recordings/x5.insv
tests/fixtures/recordings/x6.insv
```

Use a descriptive suffix for additional samples, such as `x5-underwater.insv`.
For recordings with paired files or chapters, retain all required files and use
their original filenames with the camera name as a prefix if needed. Record the
original filenames in the sample description.

INSV files in this directory use Git LFS. Install Git LFS, then run once per
checkout:

```sh
git lfs install --local
git lfs pull --include='tests/fixtures/recordings/*.insv,tests/fixtures/recordings/*.INSV'
```

After copying a recording here, add and verify it before committing:

```sh
git add tests/fixtures/recordings/x4.insv
git lfs status
git lfs ls-files
```

Commit the LFS pointer with the sample description. `git push` uploads the
recording through the LFS pre-push hook. Keep local LFS objects cached for
reuse. For a source-only clone, use
`GIT_LFS_SKIP_SMUDGE=1 git clone <repository-url>`; fetch recordings later with
the `git lfs pull` command above.

For each sample, document its source, redistribution permission or license,
camera model and firmware, recording mode, resolution/frame rate, bit depth,
environment, housing/accessories, original filenames, SHA-256, and intended test
coverage. Mark unknown details explicitly. Add only recordings permitted for
redistribution.

Recordings are excluded from published Rust and Python packages. Adding one does
not automatically enable real-media tests or qualify its camera/mode. See
[the testing strategy](../../../docs/testing.md#licensed-integration-corpus) for
the existing environment variables and recording-specific expectations.
