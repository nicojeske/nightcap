//! Installs Nightcap's Vulkan layer for this user: the 64- and 32-bit libraries into `nightcap/layer/`
//! and their manifests into `vulkan/implicit_layer.d/`, both under `$XDG_DATA_HOME`. Run at every start:
//! whatever is missing or differs from the bundled copy is replaced by a rename, so a running Game keeps
//! the file it has mapped.

use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};
use serde_json::json;

use crate::recording::writer::write_atomically;

/// The library's name, both in the bundle's `64/` and `32/` and installed.
const LIBRARY: &str = "libnightcap_layer.so";

/// Installs the libraries `bundle` holds into `data_home`, with their manifests. Returns the files it
/// wrote: none if everything was current.
pub fn install(bundle: &Path, data_home: &Path) -> Result<Vec<PathBuf>> {
    let mut wrote = vec![];
    for bits in ["64", "32"] {
        let source = bundle.join(bits).join(LIBRARY);
        let library = match std::fs::read(&source) {
            Ok(library) => library,
            Err(e) => {
                log::warn!("no {bits}-bit layer to install: {}: {e}", source.display());
                continue;
            }
        };
        let so = data_home.join("nightcap/layer").join(bits).join(LIBRARY);
        let manifest = data_home.join(format!("vulkan/implicit_layer.d/nightcap_{bits}.json"));
        // the library first: a manifest must never name one that isn't there yet
        replace_if_outdated(&so, &library, &mut wrote)?;
        replace_if_outdated(&manifest, manifest_of(bits, &so)?.as_bytes(), &mut wrote)?;
    }
    Ok(wrote)
}

/// The implicit layer's manifest. Only `disable_environment`: the layer itself stays passive without
/// `SteamAppId`. The path is absolute, as pressure-vessel copies manifests away from their libraries, and
/// the two bitnesses need names of their own (the loader skips the one of the wrong bitness).
fn manifest_of(bits: &str, library: &Path) -> Result<String> {
    let library = library.to_str().with_context(|| format!("{} isn't UTF-8", library.display()))?;
    let manifest = json!({
        "file_format_version": "1.1.2",
        "layer": {
            "name": format!("VK_LAYER_NIGHTCAP_capture_{bits}"),
            "type": "GLOBAL",
            "library_path": library,
            "api_version": "1.4.303",
            "implementation_version": "1",
            "description": "Nightcap: hands a Game's frames to the recorder",
            "disable_environment": { "NIGHTCAP_DISABLE": "1" },
        },
    });
    Ok(format!("{manifest:#}\n"))
}

/// Writes `file` unless it already holds `contents`, by a rename: whoever has the old file open keeps it.
fn replace_if_outdated(file: &Path, contents: &[u8], wrote: &mut Vec<PathBuf>) -> Result<()> {
    if std::fs::read(file).is_ok_and(|installed| installed == contents) {
        return Ok(());
    }
    let dir = file.parent().context("the file has no folder")?;
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    write_atomically(file, contents)?;
    wrote.push(file.to_path_buf());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::io::Read;
    use std::os::unix::fs::MetadataExt;

    struct Dirs {
        _tmp: tempfile::TempDir,
        bundle: PathBuf,
        data: PathBuf,
    }

    fn dirs() -> Dirs {
        let tmp = tempfile::tempdir().unwrap();
        let (bundle, data) = (tmp.path().join("bundle"), tmp.path().join("share"));
        for (bits, so) in [("64", "sixty-four"), ("32", "thirty-two")] {
            fs::create_dir_all(bundle.join(bits)).unwrap();
            fs::write(bundle.join(bits).join("libnightcap_layer.so"), so).unwrap();
        }
        Dirs { _tmp: tmp, bundle, data }
    }

    fn manifest(data: &Path, bits: &str) -> serde_json::Value {
        let file = data.join(format!("vulkan/implicit_layer.d/nightcap_{bits}.json"));
        serde_json::from_str(&fs::read_to_string(file).unwrap()).unwrap()
    }

    #[test]
    fn each_bitness_gets_its_library_and_a_manifest_naming_it_absolutely() {
        let d = dirs();
        install(&d.bundle, &d.data).unwrap();
        for bits in ["64", "32"] {
            let so = d.data.join(format!("nightcap/layer/{bits}/libnightcap_layer.so"));
            assert_eq!(fs::read(&so).unwrap(), fs::read(d.bundle.join(bits).join("libnightcap_layer.so")).unwrap());
            let layer = &manifest(&d.data, bits)["layer"];
            assert_eq!(layer["name"], format!("VK_LAYER_NIGHTCAP_capture_{bits}"));
            assert_eq!(layer["type"], "GLOBAL");
            assert_eq!(layer["library_path"], so.to_str().unwrap());
            assert_eq!(layer["disable_environment"], serde_json::json!({ "NIGHTCAP_DISABLE": "1" }));
            // the layer gates itself on SteamAppId: the loader would compare a value exactly
            assert_eq!(layer.get("enable_environment"), None);
        }
    }

    #[test]
    fn what_is_current_is_left_alone() {
        let d = dirs();
        assert_eq!(install(&d.bundle, &d.data).unwrap().len(), 4);
        assert_eq!(install(&d.bundle, &d.data).unwrap(), Vec::<PathBuf>::new());
    }

    #[test]
    fn what_is_missing_or_differs_is_put_back() {
        let d = dirs();
        install(&d.bundle, &d.data).unwrap();
        let so = d.data.join("nightcap/layer/32/libnightcap_layer.so");
        let json = d.data.join("vulkan/implicit_layer.d/nightcap_64.json");
        fs::write(&so, "older").unwrap();
        fs::remove_file(&json).unwrap();
        let mut wrote = install(&d.bundle, &d.data).unwrap();
        wrote.sort();
        assert_eq!(wrote, [so.clone(), json]);
        assert_eq!(fs::read(so).unwrap(), b"thirty-two");
    }

    #[test]
    fn a_running_game_keeps_the_library_it_has_open() {
        let d = dirs();
        install(&d.bundle, &d.data).unwrap();
        let so = d.data.join("nightcap/layer/64/libnightcap_layer.so");
        let mut held = fs::File::open(&so).unwrap();
        fs::write(d.bundle.join("64/libnightcap_layer.so"), "a newer one").unwrap();
        install(&d.bundle, &d.data).unwrap();
        let mut seen = String::new();
        held.read_to_string(&mut seen).unwrap();
        assert_eq!(seen, "sixty-four");
        assert_ne!(held.metadata().unwrap().ino(), fs::metadata(&so).unwrap().ino());
        assert_eq!(fs::read(so).unwrap(), b"a newer one");
    }

    #[test]
    fn a_bitness_the_bundle_lacks_is_skipped() {
        let d = dirs();
        fs::remove_dir_all(d.bundle.join("32")).unwrap();
        assert_eq!(install(&d.bundle, &d.data).unwrap().len(), 2);
        assert!(!d.data.join("vulkan/implicit_layer.d/nightcap_32.json").exists());
    }
}
