//! The draft of one commit: the one place every file of a release is collected before the release goes public.
//!
//! The rules, which a release flow shares whatever it builds:
//!
//! * one draft per commit, tagged `<prefix><commit>`; drafts of different commits never meet;
//! * every upload is checked by size on the release itself: the forge keeps the part of an interrupted upload, so a
//!   wrong-size file of a DRAFT is removed and uploaded again, and a file of the right size is never touched;
//! * a file whose bytes differ from the one the draft holds is replaced only when the caller says so ([`Draft::put`]) and
//!   only while the release is a draft; a public release is final;
//! * publishing a draft is renaming it to its public tag ([`Draft::publish`]): the forge makes the tag then.
//!
//! The functions of the module work on a [`Api`] (any forge whose driver does releases) and on files of the disk; the
//! pure steps they are made of are the `release_*` operations of [`crate::Face`].
use crate::{Api, Error, ReleaseFile, ReleaseInfo, RepoId, Result};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs,
    io::Read,
    path::{Path, PathBuf},
    time::Duration,
};

/// The name of the file that lists the checksum of every other file of a release.
pub const SUMS: &str = "SHA256SUMS";

/// How often a file is uploaded before the draft gives up on it.
const UPLOAD_ATTEMPTS: u32 = 4;

/// What putting one file into the draft did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PutOutcome {
    /// The draft held exactly these bytes already.
    Unchanged,
    /// The draft did not hold the file.
    Added,
    /// The draft held other bytes under that name and now holds these.
    Replaced,
}

/// The seconds an upload of `size` bytes may take: 600 s, plus 1 s per 20 KB (a slow uplink). A program that makes its own
/// [`crate::http::Client`] sets the client's timeout to at least this for the largest file it uploads.
pub fn upload_limit(size: u64) -> u64 {
    size / 20_000 + 600
}

/// The tag of a draft: the prefix (`build-` or `build-<product>-`) and the commit.
pub fn tag_of(prefix: &str, sha: &str) -> String {
    format!("{prefix}{sha}")
}

/// Forty lowercase hexadecimal digits: a commit named in full.
pub fn valid_sha(sha: &str) -> bool {
    sha.len() == 40
        && sha
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// A file name an asset can carry: plain, never a hidden file.
pub fn plain_asset_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 200
        && !name.starts_with('.')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._+-".contains(&b))
}

fn refused(message: impl Into<String>) -> Error {
    Error::Refused(message.into())
}

fn io(path: &Path, error: std::io::Error) -> Error {
    refused(format!("cannot read {}: {error}", path.display()))
}

/// SHA-256 of a file, streamed.
pub fn sha256_file(path: &Path) -> Result<String> {
    let mut file = fs::File::open(path).map_err(|error| io(path, error))?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 1 << 20];
    loop {
        let n = file.read(&mut buffer).map_err(|error| io(path, error))?;
        if n == 0 {
            break;
        }
        hasher.update(&buffer[..n]);
    }
    // The digest of sha2 0.11 no longer prints as hex by itself: each byte is written as two lowercase hex digits.
    Ok(hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

/// The files of a directory (flat, regular) by name with their SHA-256; anything else is refused.
pub fn snapshot(dir: &Path) -> Result<BTreeMap<String, String>> {
    let mut files = BTreeMap::new();
    for entry in fs::read_dir(dir).map_err(|error| io(dir, error))? {
        let entry = entry.map_err(|error| io(dir, error))?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let kind = entry.file_type().map_err(|error| io(dir, error))?;
        if !kind.is_file() {
            return Err(refused(format!(
                "{name} in {} is not a regular file: a release is a flat set of files",
                dir.display()
            )));
        }
        if !plain_asset_name(&name) {
            return Err(refused(format!("{name:?} is not a name an asset can have")));
        }
        files.insert(name.clone(), sha256_file(&entry.path())?);
    }
    Ok(files)
}

/// `SHA256SUMS` text for `files` (name -> sha256): coreutils format, byte order, the sums file itself left out.
pub fn sums_text(files: &BTreeMap<String, String>) -> String {
    files
        .iter()
        .filter(|(name, _)| name.as_str() != SUMS)
        .map(|(name, sha)| format!("{sha}  {name}\n"))
        .collect()
}

/// The state of the commit status `context` on `sha` (`success`, `pending`, `failure`, `error`); `None` when the commit has
/// no such status. The forge lists a context's updates newest first: the first is the current one.
pub fn context_status(
    api: &dyn Api,
    repo: &RepoId,
    sha: &str,
    context: &str,
) -> Result<Option<crate::StatusState>> {
    Ok(api
        .statuses(repo, sha)?
        .into_iter()
        .find(|status| status.context == context)
        .map(|status| status.state))
}

/// The commit a tag names, when the tag exists.
pub fn tag_commit(api: &dyn Api, repo: &RepoId, tag: &str) -> Result<Option<String>> {
    Ok(api.tag(repo, tag)?.map(|tag| tag.sha))
}

/// A release holds each file name once: the forge would list a second upload of a name beside the first (a timed-out
/// upload the forge finished late), and a public release must not carry both.
pub fn no_duplicates(release: &ReleaseInfo) -> Result<()> {
    let mut seen = std::collections::BTreeSet::new();
    for file in &release.files {
        if !seen.insert(file.name.as_str()) {
            return Err(refused(format!(
                "the release {} holds the file {} twice: delete the draft and release again",
                release.tag, file.name
            )));
        }
    }
    Ok(())
}

/// One draft release of one commit on one forge.
pub struct Draft<'a> {
    api: &'a dyn Api,
    reader: Option<&'a dyn Api>,
    repo: RepoId,
    prefix: String,
    sha: String,
    release: ReleaseInfo,
    /// What this run uploaded, name to size: what a broken attempt left may be listed long after it (see [`Draft::look`]).
    sent: BTreeMap<String, u64>,
    /// The pause before an upload is repeated grows with each attempt.
    pub retry_delay: Duration,
}

impl<'a> Draft<'a> {
    /// The release `<prefix><sha>`, if there is one (the draft, or a public release that went by its tag). Its target must
    /// be this commit.
    pub fn find(
        api: &'a dyn Api,
        repo: &RepoId,
        prefix: &str,
        sha: &str,
    ) -> Result<Option<Draft<'a>>> {
        let tag = tag_of(prefix, sha);
        let Some(release) = api.release_by_tag(repo, &tag)? else {
            return Ok(None);
        };
        if release.target != sha && !release.target.is_empty() {
            return Err(refused(format!(
                "release {tag} targets {} and not the commit it is named after",
                release.target
            )));
        }
        no_duplicates(&release)?;
        Ok(Some(Draft {
            api,
            reader: None,
            repo: repo.clone(),
            prefix: prefix.to_owned(),
            sha: sha.to_owned(),
            release,
            sent: BTreeMap::new(),
            retry_delay: Duration::from_secs(20),
        }))
    }

    /// The draft of `sha`, created when missing. A draft that went public is an error.
    pub fn ensure(
        api: &'a dyn Api,
        repo: &RepoId,
        prefix: &str,
        sha: &str,
        title: &str,
        notes: &str,
    ) -> Result<Draft<'a>> {
        if let Some(draft) = Draft::find(api, repo, prefix, sha)? {
            draft.require_draft()?;
            return Ok(draft);
        }
        let tag = tag_of(prefix, sha);
        // The tag of a draft does not exist yet; one that does must be this commit's.
        match tag_commit(api, repo, &tag)? {
            None => {}
            Some(commit) if commit == sha => {}
            Some(_) => {
                return Err(refused(format!(
                    "existing tag {tag} targets another commit"
                )))
            }
        }
        api.create_draft(
            repo,
            &crate::NewRelease {
                tag: tag.clone(),
                target: sha.to_owned(),
                title: title.to_owned(),
                notes: notes.to_owned(),
            },
        )?;
        Draft::find(api, repo, prefix, sha)?
            .ok_or_else(|| refused(format!("the forge did not keep the new draft {tag}")))
    }

    /// Read files back with `reader` first (a credential that may read the files of a draft, which the credential that
    /// writes may not on some forges); the writing one is the fallback.
    pub fn read_with(mut self, reader: &'a dyn Api) -> Self {
        self.reader = Some(reader);
        self
    }

    pub fn release(&self) -> &ReleaseInfo {
        &self.release
    }

    pub fn is_draft(&self) -> bool {
        self.release.draft
    }

    pub fn tag(&self) -> String {
        tag_of(&self.prefix, &self.sha)
    }

    /// The draft is still a draft, else the refusal: a public release is final.
    pub fn require_draft(&self) -> Result<()> {
        if self.release.draft {
            Ok(())
        } else {
            Err(refused(format!(
                "release {} is public: its files are final",
                self.release.tag
            )))
        }
    }

    /// Read the release again from the forge.
    pub fn reload(&mut self) -> Result<()> {
        self.look(None)
    }

    /// Read the release again and remove what broken uploads of this run left in the draft.
    ///
    /// The forge keeps what arrived before a connection broke and may list it only minutes later. A look right after
    /// the failed attempt then finds nothing, and the part turns up beside the whole file the next attempt brought:
    /// without this, [`no_duplicates`] would refuse the release for a leftover of our own.
    ///
    /// While `sending` is being uploaded, each file of that name is an attempt's (the draft held none before): all go but
    /// one of the right size. Of the other files this run sent, only one of another size goes, and only beside one of the
    /// right size: a file standing alone may be what another job has put in its place.
    fn look(&mut self, sending: Option<&str>) -> Result<()> {
        let tag = self.tag();
        let mut release = self
            .api
            .release_by_tag(&self.repo, &tag)?
            .ok_or_else(|| refused(format!("the draft {tag} is gone")))?;
        if release.draft {
            let mut left = Vec::new();
            for (name, size) in &self.sent {
                let (whole, parts): (Vec<&ReleaseFile>, Vec<&ReleaseFile>) = release
                    .files
                    .iter()
                    .filter(|file| file.name == *name)
                    .partition(|file| file.size == *size);
                if sending == Some(name.as_str()) {
                    left.extend(whole.into_iter().skip(1).chain(parts).cloned());
                } else if !whole.is_empty() {
                    left.extend(parts.into_iter().cloned());
                }
            }
            for file in &left {
                eprintln!(
                    "release: removing what a broken upload of {} left in the draft ({} of {} bytes)",
                    file.name, file.size, self.sent[&file.name]
                );
                self.api
                    .delete_release_file(&self.repo, release.id, file.id)?;
            }
            release
                .files
                .retain(|file| left.iter().all(|gone| gone.id != file.id));
        }
        no_duplicates(&release)?;
        self.release = release;
        Ok(())
    }

    /// Delete the file `name` from the draft (a no-op when it is absent).
    pub fn delete_file(&mut self, name: &str) -> Result<()> {
        let Some(held) = self.release.file(name).cloned() else {
            return Ok(());
        };
        self.require_draft()?;
        self.api
            .delete_release_file(&self.repo, self.release.id, held.id)?;
        self.reload()
    }

    /// Remove a wrong-size file of `name` (a part of an interrupted upload). Returns whether one went.
    pub fn drop_wrong_size(&mut self, name: &str, size: u64) -> Result<bool> {
        let Some(held) = self.release.file(name).cloned() else {
            return Ok(false);
        };
        if held.size == size {
            return Ok(false);
        }
        self.require_draft()?;
        eprintln!(
            "release: removing the truncated draft file {name} ({} of {size} bytes)",
            held.size
        );
        self.api
            .delete_release_file(&self.repo, self.release.id, held.id)?;
        self.reload()?;
        Ok(true)
    }

    /// Upload one file the draft does not hold yet: up to four attempts, each followed by a look at the draft (the forge may
    /// finish storing what the client gave up on; [`Draft::look`] removes that). The file is held when the draft lists it
    /// with the file's size.
    fn upload(&mut self, name: &str, path: &Path) -> Result<()> {
        let bytes = fs::read(path).map_err(|error| io(path, error))?;
        let size = bytes.len() as u64;
        self.sent.insert(name.to_owned(), size);
        for attempt in 1..=UPLOAD_ATTEMPTS {
            self.require_draft()?;
            let failed = match self.api.upload_release_file(
                &self.repo,
                self.release.id,
                name,
                &bytes,
            ) {
                Ok(_) => false,
                Err(error) => {
                    eprintln!(
                        "release: upload of {name} failed (attempt {attempt} of {UPLOAD_ATTEMPTS}): {error}"
                    );
                    true
                }
            };
            // A pause only after a failure: the forge may still be storing what the client gave up on.
            if failed && attempt < UPLOAD_ATTEMPTS && !self.retry_delay.is_zero() {
                std::thread::sleep(self.retry_delay * attempt);
            }
            self.look(Some(name))?;
            if self
                .release
                .file(name)
                .is_some_and(|held| held.size == size)
            {
                return Ok(());
            }
        }
        Err(refused(format!(
            "could not upload {name} to {}",
            self.release.tag
        )))
    }

    /// The bytes of one file of the release: the reading credential first, the writing one second.
    pub fn download(&self, file: &ReleaseFile) -> Result<Vec<u8>> {
        let mut last = None;
        for api in self.reader.into_iter().chain([self.api]) {
            match api.download_release_file(&self.repo, file) {
                Ok(Some(bytes)) => return Ok(bytes),
                Ok(None) => last = Some(format!("the forge has no file {}", file.name)),
                Err(error) => last = Some(error.to_string()),
            }
        }
        Err(refused(format!(
            "cannot read the release file {}: {} (a credential that writes may not read the files of a draft; configure a reading one)",
            file.name,
            last.unwrap_or_default()
        )))
    }

    /// One file of the release into `destination`.
    pub fn fetch(&self, name: &str, destination: &Path) -> Result<()> {
        let file = self.release.file(name).ok_or_else(|| {
            refused(format!(
                "the release {} has no file {name}",
                self.release.tag
            ))
        })?;
        fs::write(destination, self.download(file)?).map_err(|error| io(destination, error))
    }

    /// Every file of the release into `dir` (which must exist); the names. The forge says what the files are
    /// called, so a name that is not one an asset can have (a path, `..`) refuses the whole fetch before
    /// anything is written.
    pub fn fetch_all(&self, dir: &Path) -> Result<Vec<String>> {
        if let Some(file) = self
            .release
            .files
            .iter()
            .find(|file| !plain_asset_name(&file.name))
        {
            return Err(refused(format!(
                "the release {} holds a file named {:?}, which is not a name an asset can have",
                self.release.tag, file.name
            )));
        }
        let mut names = Vec::new();
        for file in &self.release.files {
            self.fetch(&file.name, &dir.join(&file.name))?;
            names.push(file.name.clone());
        }
        Ok(names)
    }

    /// Upload every file of `files` the draft does not hold yet. What it holds was settled by the caller beforehand.
    pub fn upload_missing(&mut self, files: &BTreeMap<String, PathBuf>) -> Result<()> {
        for (name, path) in files {
            if self.release.file(name).is_none() {
                self.upload(name, path)?;
                eprintln!("release: {name} uploaded");
            }
        }
        self.reload()
    }

    /// The draft ends up holding `path` under its own name. Only a draft changes.
    pub fn put(&mut self, path: &Path) -> Result<PutOutcome> {
        self.require_draft()?;
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|n| plain_asset_name(n))
            .ok_or_else(|| {
                refused(format!(
                    "{} is not a file a release file can come from",
                    path.display()
                ))
            })?
            .to_owned();
        let size = fs::metadata(path).map_err(|error| io(path, error))?.len();
        let mut outcome = PutOutcome::Added;
        if let Some(held) = self.release.file(&name).cloned() {
            outcome = PutOutcome::Replaced;
            // Same size: the bytes decide. A file that cannot be read back is an error, not "different": the
            // draft is never rewritten on a guess.
            if held.size == size {
                let theirs = self.download(&held)?;
                if theirs == fs::read(path).map_err(|error| io(path, error))? {
                    return Ok(PutOutcome::Unchanged);
                }
            }
            self.api
                .delete_release_file(&self.repo, self.release.id, held.id)?;
            self.reload()?;
        }
        self.upload(&name, path)?;
        Ok(outcome)
    }

    /// Make the draft the public release `tag`: the forge creates the tag on the draft's commit. Only a draft is published.
    pub fn publish(&mut self, tag: &str, title: &str, notes: &str) -> Result<ReleaseInfo> {
        self.require_draft()?;
        let published = self
            .api
            .publish_release(&self.repo, self.release.id, tag, title, notes)?;
        Ok(published)
    }

    /// Like [`Draft::publish`], as a prerelease (not the forge's "latest", shown apart).
    pub fn publish_prerelease(
        &mut self,
        tag: &str,
        title: &str,
        notes: &str,
    ) -> Result<ReleaseInfo> {
        self.require_draft()?;
        self.api
            .publish_prerelease(&self.repo, self.release.id, tag, title, notes)
    }

    /// Delete the draft with its files (never a public release).
    pub fn discard(self) -> Result<()> {
        self.require_draft()?;
        self.api.delete_release(&self.repo, self.release.id)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sums_are_coreutils_lines_in_byte_order_without_the_sums_file() {
        let mut files = BTreeMap::new();
        files.insert("b.txt".to_owned(), "22".repeat(32));
        files.insert("A.txt".to_owned(), "11".repeat(32));
        files.insert(SUMS.to_owned(), "00".repeat(32));
        let text = sums_text(&files);
        assert_eq!(
            text,
            format!("{}  A.txt\n{}  b.txt\n", "11".repeat(32), "22".repeat(32))
        );
    }

    #[test]
    fn a_directory_snapshot_refuses_anything_but_flat_plain_files() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("a.bin"), b"x").unwrap();
        assert_eq!(snapshot(dir.path()).unwrap().len(), 1);
        fs::create_dir(dir.path().join("sub")).unwrap();
        assert!(snapshot(dir.path())
            .unwrap_err()
            .to_string()
            .contains("flat set"));
        fs::remove_dir(dir.path().join("sub")).unwrap();
        fs::write(dir.path().join(".hidden"), b"x").unwrap();
        assert!(snapshot(dir.path()).is_err());
    }

    #[test]
    fn the_sha256_of_a_file_is_sixty_four_lowercase_hex_digits() {
        let dir = tempfile::tempdir().unwrap();
        let abc = dir.path().join("abc");
        fs::write(&abc, b"abc").unwrap();
        assert_eq!(
            sha256_file(&abc).unwrap(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        let empty = dir.path().join("empty");
        fs::write(&empty, b"").unwrap();
        assert_eq!(
            sha256_file(&empty).unwrap(),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        // a file larger than the 1 MiB read buffer is read in two parts and still gives a full digest
        let big = dir.path().join("big");
        fs::write(&big, vec![b'a'; (1 << 20) + 5]).unwrap();
        assert_eq!(sha256_file(&big).unwrap().len(), 64);
    }

    #[test]
    fn commit_ids_are_forty_lowercase_hex_digits() {
        assert!(valid_sha(&"a".repeat(40)));
        assert!(!valid_sha(&"A".repeat(40)));
        assert!(!valid_sha(&"a".repeat(39)));
        assert_eq!(
            tag_of("build-", &"b".repeat(40)),
            format!("build-{}", "b".repeat(40))
        );
        assert_eq!(
            tag_of("build-cli-", &"b".repeat(40)),
            format!("build-cli-{}", "b".repeat(40))
        );
    }

    #[test]
    fn an_upload_has_the_time_of_a_slow_uplink() {
        assert_eq!(upload_limit(0), 600);
        assert_eq!(upload_limit(20_000_000), 1_600);
    }
}
