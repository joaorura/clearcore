//! The original `DeepFilterNet3` (noise reduction only, no voice isolation), shipped since
//! v0.1.0-beta.4 as the second selectable model next to the voice isolation (pDFNet3 Pro v7).
//!
//! The model is the three stateful graphs of `models/stateful/` (`enc.onnx`, `erb_dec.onnx`,
//! `df_dec.onnx`): the upstream `DeepFilterNet3` weights (`Rikorose/DeepFilterNet` v0.5.6,
//! `MIT OR Apache-2.0`, asset `df-compatible-release-asset-v1`) with the recurrent states exposed
//! as graph ports so every 10 ms hop runs with `S = 1`. Every graph is pinned by SHA-256
//! ([`crate::APPROVED_STATEFUL_DIGESTS`]); a missing or tampered file loads nothing.
//!
//! Search: `<dir>/stateful/` over the same candidate directories as the pDFNet3 Pro archives
//! ([`crate::pdfnet3_bundle::candidate_model_dirs`]); the first directory holding `enc.onnx`
//! is the one used (a tampered file does not make the search continue).

use std::path::{Path, PathBuf};

use crate::pdfnet3_bundle::{BundledModelError, candidate_model_dirs, sha256_hex};
use crate::{ArchiveGraphs, PdfNet3DevError};

/// Sub-directory of a models directory holding the three graphs.
pub const DFN3_BUNDLE_DIR: &str = "stateful";
/// Model id reported in the status (`noise_model` = `dfn3`).
pub const DFN3_MODEL_ID: &str = "deepfilternet3";
/// Human label of the model.
pub const DFN3_MODEL_LABEL: &str = "DeepFilterNet3";
/// Provenance asset id of the weights.
pub const DFN3_ASSET_ID: &str = "df-compatible-release-asset-v1";
/// The three graphs, in execution order, with the pinned digest of each.
pub const DFN3_GRAPH_FILES: [&str; 3] = ["enc.onnx", "erb_dec.onnx", "df_dec.onnx"];
/// Upper bound accepted for one graph file (the real ones are 2-4 MB).
const MAX_GRAPH_BYTES: u64 = 64 * 1024 * 1024;

#[cfg(feature = "ort")]
const fn pinned_digests() -> [&'static str; 3] {
    let d = crate::APPROVED_STATEFUL_DIGESTS;
    [d.enc, d.erb_dec, d.df_dec]
}

#[cfg(not(feature = "ort"))]
const fn pinned_digests() -> [&'static str; 3] {
    [
        "b144f14c9daa1adac96fc4a055abd92c052bd09907f07b7f22c8a42e4f72ce15",
        "fca0f1a8eadb80aae276574c91508b14e7007b4b4845de57bb75d9192b041a49",
        "26470a38540042085608fc4d57beb6bd02152706bdcfbd583fe292d7e9874181",
    ]
}

/// First `<dir>/stateful/` holding `enc.onnx`, over `dirs` in order.
#[must_use]
pub fn find_dfn3_dir_in(dirs: &[PathBuf]) -> Option<PathBuf> {
    dirs.iter()
        .map(|dir| dir.join(DFN3_BUNDLE_DIR))
        .find(|candidate| {
            DFN3_GRAPH_FILES
                .iter()
                .all(|file| candidate.join(file).is_file())
        })
}

/// [`find_dfn3_dir_in`] over [`candidate_model_dirs`].
#[must_use]
pub fn find_dfn3_dir() -> Option<PathBuf> {
    find_dfn3_dir_in(&candidate_model_dirs())
}

fn read_pinned(path: &Path, expected: &str) -> Result<Vec<u8>, BundledModelError> {
    use std::io::Read as _;
    let invalid = BundledModelError::Invalid;
    let file = std::fs::File::open(path).map_err(|_| invalid(PdfNet3DevError::AssetUnreadable))?;
    let mut bytes = Vec::new();
    file.take(MAX_GRAPH_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| invalid(PdfNet3DevError::AssetUnreadable))?;
    if bytes.len() as u64 > MAX_GRAPH_BYTES {
        return Err(invalid(PdfNet3DevError::AssetTooLarge));
    }
    if sha256_hex(&bytes) == expected {
        Ok(bytes)
    } else {
        Err(invalid(PdfNet3DevError::HashMismatch))
    }
}

/// Reads and verifies the three graphs of `dir` (every one against its pinned SHA-256).
pub fn read_dfn3_graphs(dir: &Path) -> Result<ArchiveGraphs, BundledModelError> {
    let [enc, erb, df] = pinned_digests();
    Ok(ArchiveGraphs {
        enc: read_pinned(&dir.join(DFN3_GRAPH_FILES[0]), enc)?,
        erb_dec: read_pinned(&dir.join(DFN3_GRAPH_FILES[1]), erb)?,
        df_dec: read_pinned(&dir.join(DFN3_GRAPH_FILES[2]), df)?,
    })
}

/// Locates (over `dirs`) and verifies the original `DeepFilterNet3`.
pub fn load_dfn3_graphs_from(dirs: &[PathBuf]) -> Result<ArchiveGraphs, BundledModelError> {
    let dir = find_dfn3_dir_in(dirs).ok_or(BundledModelError::NotFound)?;
    read_dfn3_graphs(&dir)
}

/// [`load_dfn3_graphs_from`] over [`candidate_model_dirs`].
pub fn load_dfn3_graphs() -> Result<ArchiveGraphs, BundledModelError> {
    load_dfn3_graphs_from(&candidate_model_dirs())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn repo_models() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../models")
    }

    #[test]
    fn the_repository_graphs_are_found_and_match_the_pins() {
        let dirs = vec![PathBuf::from("/nonexistent/models"), repo_models()];
        let dir = find_dfn3_dir_in(&dirs).expect("models/stateful");
        assert!(dir.ends_with("stateful"));
        let graphs = load_dfn3_graphs_from(&dirs).expect("verified graphs");
        assert!(graphs.enc.len() > 1_000_000);
        assert!(graphs.erb_dec.len() > 1_000_000);
        assert!(graphs.df_dec.len() > 1_000_000);
    }

    #[test]
    fn a_missing_directory_is_not_found() {
        let dirs = vec![PathBuf::from("/nonexistent/models")];
        assert_eq!(
            load_dfn3_graphs_from(&dirs).err(),
            Some(BundledModelError::NotFound)
        );
    }

    #[test]
    fn a_tampered_graph_is_refused_and_the_search_does_not_continue() {
        let tmp = tempfile::tempdir().unwrap();
        let stateful = tmp.path().join(DFN3_BUNDLE_DIR);
        std::fs::create_dir_all(&stateful).unwrap();
        for file in DFN3_GRAPH_FILES {
            std::fs::copy(
                repo_models().join(DFN3_BUNDLE_DIR).join(file),
                stateful.join(file),
            )
            .unwrap();
        }
        let mut bytes = std::fs::read(stateful.join("df_dec.onnx")).unwrap();
        let last = bytes.len() - 1;
        bytes[last] ^= 0x01;
        std::fs::write(stateful.join("df_dec.onnx"), bytes).unwrap();
        let dirs = vec![tmp.path().to_path_buf(), repo_models()];
        let error = load_dfn3_graphs_from(&dirs).err().expect("refused");
        assert_eq!(error.code(), "MODEL_HASH_MISMATCH");
    }

    #[test]
    fn a_directory_missing_a_graph_is_skipped() {
        let tmp = tempfile::tempdir().unwrap();
        let stateful = tmp.path().join(DFN3_BUNDLE_DIR);
        std::fs::create_dir_all(&stateful).unwrap();
        std::fs::copy(
            repo_models().join(DFN3_BUNDLE_DIR).join("enc.onnx"),
            stateful.join("enc.onnx"),
        )
        .unwrap();
        assert_eq!(find_dfn3_dir_in(&[tmp.path().to_path_buf()]), None);
        let found = find_dfn3_dir_in(&[tmp.path().to_path_buf(), repo_models()]).unwrap();
        assert!(found.starts_with(repo_models()));
    }
}
