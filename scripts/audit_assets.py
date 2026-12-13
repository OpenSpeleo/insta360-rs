"""Compare the checked-in bundle against the supplied Studio and Linux SDK trees."""

import argparse
import hashlib
import json
import tarfile
from collections import defaultdict
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
REPORT = ROOT / "docs/insv-evidence/sources.json"
# The same six NUL-separated strings in each universal executable.
CATALOG = {"Frameworks/libstudio_worker.dylib": 0xD0F33AC, "MacOS/studio-main": 0xCFF0697}


def digest(stream):
    h = hashlib.sha256()
    while chunk := stream.read(1024 * 1024):
        h.update(chunk)
    return h.hexdigest()


def inventory(root):
    files = {}
    for path in sorted(root.rglob("*"), key=lambda p: p.parts):
        if path.is_symlink() or not path.is_file():
            continue
        relative = path.relative_to(root).as_posix()
        with path.open("rb") as stream:
            files[relative] = digest(stream)
    return files, summary(files)


def summary(files):
    tree = hashlib.sha256()
    for relative, sha in files.items():
        tree.update(f"{sha}  {relative}\n".encode())
    return {"files": len(files), "inventory_sha256": tree.hexdigest()}


def debian_files(package):
    # Stream the data member of the Debian ar archive. Nothing is extracted.
    with package.open("rb") as stream:
        if stream.read(8) != b"!<arch>\n":
            raise ValueError(f"Invalid archive {package}")
        while header := stream.read(60):
            if header[:16].strip() == b"data.tar.gz":
                with tarfile.open(fileobj=stream, mode="r|gz", bufsize=1024 * 1024) as tar:
                    return {
                        item.name.removeprefix("./"): digest(tar.extractfile(item))
                        for item in tar
                        if item.isfile()
                    }
            length = int(header[48:58])
            stream.seek(length + length % 2, 1)
    raise ValueError(f"No data.tar.gz in {package}")


def studio_catalog(studio):
    catalog = (ROOT / "data/core/assets/catalog/model_info.json").read_bytes()
    for name, offset in CATALOG.items():
        with (studio / name).open("rb") as stream:
            stream.seek(offset)
            segments = stream.read(len(catalog) + 6).split(b"\0")
        if len(segments) != 7 or segments[-1] or b"".join(segments) != catalog:
            raise ValueError(f"Review embedded model catalog in {name}")
    return catalog


def compare_models(studio, files, media, catalog):
    models = {}
    paths = {
        name.removeprefix("data/models/"): sha
        for name, sha in files.items()
        if name.startswith("data/models/")
    }
    others = dict(paths)
    for entry in sorted(json.loads(catalog)["model_config"], key=lambda m: m["id"]):
        key = str(entry["id"])
        if key in models:
            raise ValueError(f"Duplicate Studio ID {key}")
        variants = models[key] = {}
        for kind, record in entry.items():
            if not kind.endswith("_model"):
                continue
            name = record["model"]
            variant = variants[kind] = {"name": name, "platforms": record["platform"]}
            if name in paths:
                sha = paths[name]
                variant.update(sha256=sha, size=(studio / "data/models" / name).stat().st_size)
                others.pop(name, None)
                aliases = [p for p, h in media.items() if h == sha]
                if aliases:
                    variant["linux_exact_matches"] = aliases
            else:
                group = {}
                for path, sha in paths.items():
                    if path.startswith(name + "/"):
                        group[path.removeprefix(name + "/")] = sha
                        others.pop(path, None)
                if any(".mlmodelc/" in path for path in group):
                    # Defringe collections contain thousands of compiled kernel files.
                    variant["collection"] = summary(group)
                elif group:
                    variant["files"] = group
                else:
                    variant["present"] = False
    return models, others


def verify_bundle(files, catalog):
    by_digest = defaultdict(list)
    for name, sha in files.items():
        by_digest[sha].append(name)
    for name in CATALOG:
        by_digest[hashlib.sha256(catalog).hexdigest()].append(f"Studio/{name}#model_config")

    manifest = json.loads((ROOT / "src-rust/assets/model-bundle.json").read_bytes())
    imports = {}
    originals = defaultdict(hashlib.sha256)
    for asset in manifest["assets"]:
        (path,) = (ROOT / "data").glob("*/assets/" + asset["path"])
        payload = path.read_bytes()
        if (
            len(payload) != asset["byte_length"]
            or hashlib.sha256(payload).hexdigest() != asset["sha256"]
        ):
            raise ValueError(f"Stored payload differs for {asset['id']}")
        original = asset["provenance"]
        # The manifest lists the two model 197 slices in reconstruction order.
        originals[original["source_path"], original["source_sha256"]].update(payload)
        matches = by_digest[original["source_sha256"]]
        # A stale Studio import cannot be validated by falling back to a
        # still-identical Linux payload from an older generation.
        expected_source = "Studio/"
        if asset["kind"] == "camera_config":
            expected_source = "CameraSDK-"
        elif asset["id"] == "desktop-defringe-defringe-air-hr-dynamic-6fbc2886-ins":
            expected_source = "MediaSDK-"
        if not matches or not matches[0].startswith(expected_source):
            raise ValueError(f"Review the current source for {asset['id']}: {matches}")
        imports[asset["id"]] = {
            "import_release": original["sdk_release"],
            "source_sha256": original["source_sha256"],
            "exact_matches": matches,
        }
    for (path, expected), actual in originals.items():
        if actual.hexdigest() != expected:
            raise ValueError(f"Reassembled source differs for {path}")
    return imports


def compare(source):
    studio = source / "Insta360 Studio - App Contents"
    catalog = studio_catalog(studio)
    studio_files, tree = inventory(studio)
    trees = {studio.name: tree}
    linux_files = {}
    for root in sorted(source.iterdir()):
        if root.is_symlink() or not root.is_dir() or root == studio:
            continue
        linux_files[root.name], trees[root.name] = inventory(root)

    (media_name,) = (name for name in linux_files if name.startswith("MediaSDK-"))
    media = linux_files[media_name]
    (package,) = (source / media_name).glob("*.deb")
    packaged = debian_files(package)
    installed = {
        name.split("/bin/", 1)[1]: sha
        for name, sha in packaged.items()
        if "/bin/models/" in name
    }
    if installed != {name: sha for name, sha in media.items() if name.startswith("models/")}:
        raise ValueError("Packaged MediaSDK models differ from unpacked models")

    models, others = compare_models(studio, studio_files, media, catalog)
    all_files = {"Studio/" + k: v for k, v in studio_files.items()}
    for name, files in linux_files.items():
        all_files.update({name + "/" + k: v for k, v in files.items()})
    imports = verify_bundle(all_files, catalog)
    xml = {}
    for name in media:
        if name.endswith(".xml"):
            filename = Path(name).name
            alias = "data/" + ("761dd84e.xml.xml" if filename == "761dd84e.xml" else filename)
            normalized = (source / media_name / name).read_bytes().replace(b"\r\n", b"\n")
            if hashlib.sha256(normalized).hexdigest() != studio_files[alias]:
                raise ValueError(f"Classifier content changed for {name}")
            xml[name] = alias

    return {
        "source_trees": dict(sorted(trees.items())),
        "model_catalog_sha256": hashlib.sha256(catalog).hexdigest(),
        "catalog_entries": len(models),
        "models": models,
        "uncatalogued_studio_model_files": others,
        "linux_xml_matches_after_crlf_to_lf": xml,
        "bundled_assets": imports,
        "linux_files": linux_files,
        "media_deb_files": packaged,
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path, help="Root containing Studio and the Linux SDKs")
    parser.add_argument("--write", action="store_true", help="Replace the checked-in evidence")
    args = parser.parse_args()
    report = compare(args.source)
    if args.write:
        REPORT.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    elif json.loads(REPORT.read_bytes()) != report:
        raise SystemExit("Source evidence changed. Review before updating sources.json.")
    print(f"Verified {report['catalog_entries']} model IDs and {len(report['bundled_assets'])} payloads")


if __name__ == "__main__":
    main()
