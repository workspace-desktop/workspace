//! Settings is the only caller that can start a download. The manifest is
//! compiled into the binary. A file in the user's data directory cannot
//! change either the download URL or the digest used to load native code.
use rustix::fs::{fcntl_add_seals, memfd_create, MemfdFlags, SealFlags};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, Cursor, Read, Seek, SeekFrom, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Weak};
use std::time::Duration;
use voice_protocol::Speech;

// A large pack can take hours. Limit each stall, including a stalled TLS read.
fn download_agent(stall: Duration) -> ureq::Agent {
    ureq::Agent::config_builder()
        .https_only(true)
        .max_redirects(0)
        .proxy(None)
        .timeout_resolve(Some(stall))
        .timeout_connect(Some(stall))
        .timeout_recv_response(Some(stall))
        .timeout_per_read(Some(stall))
        .timeout_per_write(Some(stall))
        .build()
        .into()
}

#[derive(Deserialize)]
struct Manifest {
    shared: Vec<Asset>,
    preview: BTreeMap<String, String>,
    packs: BTreeMap<String, Vec<Asset>>,
}

#[derive(Deserialize)]
struct Asset {
    name: String,
    url: String,
    #[serde(flatten)]
    pin: Pin,
    wheel: Option<Wheel>,
}

#[derive(Deserialize)]
struct Wheel {
    member: String,
    #[serde(flatten)]
    pin: Pin,
}

#[derive(Deserialize)]
struct Pin {
    bytes: u64,
    sha256: String,
}

fn invalid() -> io::Error {
    io::ErrorKind::InvalidData.into()
}

impl Pin {
    fn read(&self, source: impl Read) -> io::Result<Vec<u8>> {
        let mut bytes = Vec::with_capacity(self.bytes as usize + 1);
        source.take(self.bytes + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 != self.bytes || hex::encode(Sha256::digest(&bytes)) != self.sha256 {
            return Err(invalid());
        }
        Ok(bytes)
    }

    fn copy_verified(
        &self,
        source: impl Read,
        mut dest: impl Write,
        owner: Option<&Weak<()>>,
    ) -> io::Result<()> {
        let mut limited = source.take(self.bytes + 1);
        let mut hasher = Sha256::new();
        let mut buf = [0u8; 64 * 1024];
        let mut total = 0u64;
        loop {
            if owner.is_some_and(|o| o.strong_count() == 0) {
                return Err(io::ErrorKind::Interrupted.into());
            }
            let n = limited.read(&mut buf)?;
            if n == 0 {
                break;
            }
            total += n as u64;
            if total > self.bytes {
                return Err(invalid());
            }
            hasher.update(&buf[..n]);
            dest.write_all(&buf[..n])?;
        }
        if total != self.bytes || hex::encode(hasher.finalize()) != self.sha256 {
            return Err(invalid());
        }
        Ok(())
    }
}

impl Asset {
    fn open(&self, path: &Path) -> io::Result<File> {
        let file = File::options()
            .read(true)
            .custom_flags(
                (rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK).bits() as i32,
            )
            .open(path)?;
        if !file.metadata()?.is_file() {
            return Err(invalid());
        }
        Ok(file)
    }

    fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
        self.pin.read(self.open(path)?)
    }

    fn verify(&self, path: &Path) -> io::Result<()> {
        self.pin.copy_verified(self.open(path)?, io::sink(), None)
    }

    fn read_memfd(
        &self,
        path: &Path,
        label: &std::ffi::CStr,
        owner: Option<&Weak<()>>,
    ) -> io::Result<File> {
        let source = self.open(path)?;
        let mut file = File::from(memfd_create(
            label,
            MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING,
        )?);
        self.pin.copy_verified(source, &mut file, owner)?;
        file.seek(SeekFrom::Start(0))?;
        fcntl_add_seals(
            &file,
            SealFlags::WRITE | SealFlags::GROW | SealFlags::SHRINK | SealFlags::SEAL,
        )?;
        Ok(file)
    }

    fn stage(&self, source: &Path, dest: &Path) -> io::Result<()> {
        use rustix::fs::{openat2, Mode, OFlags, ResolveFlags, CWD};
        let file = File::from(openat2(
            CWD,
            source,
            OFlags::RDONLY | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
            ResolveFlags::NO_SYMLINKS,
        )?);
        let info = file.metadata()?;
        if !info.is_file() || info.len() != self.pin.bytes {
            return Err(invalid());
        }
        fs::create_dir_all(dest.parent().ok_or_else(invalid)?)?;
        // A writer can still append after the metadata check.
        self.copy_pinned(file, File::create_new(dest)?)
    }

    fn copy_pinned(&self, source: impl Read, mut staged: impl Write) -> io::Result<()> {
        if io::copy(&mut source.take(self.pin.bytes + 1), &mut staged)? != self.pin.bytes {
            return Err(invalid());
        }
        Ok(())
    }

    fn download(&self, agent: &ureq::Agent, dest: &mut File) -> io::Result<()> {
        let mut response = agent.get(&self.url).call().map_err(|_| invalid())?;
        // Hugging Face redirects model files to its CDN. Keep automatic
        // redirects off for every host, including the native runtime.
        if self.url.starts_with("https://huggingface.co/") && response.status().is_redirection() {
            let location = response
                .headers()
                .get("location")
                .and_then(|v| v.to_str().ok())
                .ok_or_else(invalid)?;
            let url = model_location(location)?;
            response = agent.get(url).call().map_err(|_| invalid())?;
        }
        if response.status() != 200 {
            return Err(invalid());
        }
        let source = response.body_mut().as_reader();
        if let Some(wheel) = &self.wheel {
            // Read only the pinned shared library. Never install or run Python.
            let archive = wheel.pin.read(source)?;
            let mut zip = zip::ZipArchive::new(Cursor::new(archive)).map_err(|_| invalid())?;
            let entry = zip.by_name(&wheel.member).map_err(|_| invalid())?;
            self.pin.copy_verified(entry, dest, None)
        } else {
            self.pin.copy_verified(source, dest, None)
        }
    }
}

fn model_location(location: &str) -> io::Result<ureq::http::Uri> {
    let url = if location.starts_with("/api/resolve-cache/") {
        format!("https://huggingface.co{location}")
    } else {
        location.to_owned()
    };
    let uri: ureq::http::Uri = url.parse().map_err(|_| invalid())?;
    if uri.scheme_str() != Some("https")
        || !uri.authority().is_some_and(|a| {
            a.as_str() == "huggingface.co"
                || a.as_str().ends_with(".cdn.hf.co") && !a.as_str().contains('@')
        })
    {
        return Err(invalid());
    }
    Ok(uri)
}

pub struct Pack {
    files: Vec<(Asset, PathBuf)>,
}

pub(crate) fn data_dir() -> Option<PathBuf> {
    let dir = |name| {
        std::env::var_os(name)
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
    };
    dir("XDG_DATA_HOME").or_else(|| dir("HOME").map(|p| p.join(".local/share")))
}

impl Pack {
    pub fn installed(id: Speech) -> io::Result<Self> {
        let root = data_dir().ok_or_else(invalid)?;
        Self::at(id, &root.join("workspace/voice"))
    }

    pub fn at(id: Speech, root: &Path) -> io::Result<Self> {
        let mut manifest: Manifest =
            serde_json::from_str(include_str!("../../config/voice-packs.json"))?;
        let name = match id {
            Speech::Parakeet => "parakeet",
            Speech::MoonshineSmall => "moonshine-small",
            Speech::MoonshineTiny => "moonshine-tiny",
        };
        let mut model = manifest.packs.remove(name).ok_or_else(invalid)?;
        if let Some(preview) = manifest.preview.get(name) {
            model.extend(manifest.packs.remove(preview).ok_or_else(invalid)?);
        }
        let mut files = Vec::new();
        for (dir, assets) in [(root.to_owned(), manifest.shared), (root.join(name), model)] {
            for asset in assets {
                let path = dir.join(&asset.name);
                files.push((asset, path));
            }
        }
        Ok(Self { files })
    }

    pub fn import(id: Speech, source: &Path) -> io::Result<()> {
        let staged = Self::installed(id)?;
        let originals = Self::at(id, source)?;
        for ((asset, dest), (_, path)) in staged.files.iter().zip(originals.files) {
            asset.stage(&path, dest)?;
        }
        staged.verify()
    }

    pub fn verify(&self) -> io::Result<()> {
        for (asset, path) in &self.files {
            asset.verify(path)?;
        }
        Ok(())
    }

    pub fn download(&self) -> io::Result<()> {
        let agent = download_agent(Duration::from_secs(60));
        for (asset, path) in &self.files {
            if asset.verify(path).is_ok() {
                continue;
            }
            let dir = path.parent().ok_or_else(invalid)?;
            fs::create_dir_all(dir)?;
            let mut temp = tempfile::NamedTempFile::new_in(dir)?;
            asset.download(&agent, temp.as_file_mut())?;
            temp.as_file().sync_all()?;
            temp.persist(path)?;
        }
        self.verify()
    }

    pub(crate) fn read(&self, name: &str) -> io::Result<Vec<u8>> {
        let (asset, path) = self
            .files
            .iter()
            .find(|(a, _)| a.name == name)
            .ok_or_else(invalid)?;
        asset.read(path)
    }

    pub(crate) fn sealed_memfd(
        &self,
        name: &str,
        label: &std::ffi::CStr,
        owner: Option<&Weak<()>>,
    ) -> io::Result<File> {
        let (asset, path) = self
            .files
            .iter()
            .find(|(a, _)| a.name == name)
            .ok_or_else(invalid)?;
        asset.read_memfd(path, label, owner)
    }

    pub(crate) fn runtime(&self) -> io::Result<()> {
        // Load exactly the bytes we hashed, even if a concurrent install
        // replaces the file. The runtime cannot load siblings from the pack.
        let file = self.sealed_memfd("libonnxruntime.so", c"voice-ort", None)?;
        ort::init_from(format!("/proc/self/fd/{}", file.as_raw_fd()))
            .map_err(|_| invalid())?
            .with_logger(Arc::new(|_, _, _, _, _| {}))
            .commit();
        Ok(())
    }
}

#[cfg(test)]
impl Pack {
    pub(crate) fn spike(root: &Path, id: Speech) -> Option<Self> {
        let model = match id {
            Speech::Parakeet => return None,
            Speech::MoonshineSmall => "small-streaming-en",
            Speech::MoonshineTiny => "tiny-streaming-en",
        };
        let mut pack = Self::at(id, root).ok()?;
        for (asset, path) in &mut pack.files {
            *path = match asset.name.as_str() {
                "libonnxruntime.so" => root.join(
                    ".venv/lib/python3.14/site-packages/onnxruntime/capi/libonnxruntime.so.1.32.0",
                ),
                "silero_vad.onnx" => root.join("assets/vad/silero_vad.onnx"),
                file => root
                    .join("assets/moonshine/download.moonshine.ai/model")
                    .join(model)
                    .join("quantized_26_11_02")
                    .join(file),
            };
            if !path.is_file() {
                return None;
            }
        }
        Some(pack)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slow_downloads_can_progress_but_stalls_time_out() {
        use std::{net::TcpListener, thread};
        let agent = download_agent(Duration::from_millis(250));
        for stalled in [false, true] {
            let socket = TcpListener::bind("127.0.0.1:0").unwrap();
            let url = format!("http://{}/", socket.local_addr().unwrap());
            let writer = thread::spawn(move || {
                let (mut client, _) = socket.accept().unwrap();
                client.read_exact(&mut [0; 4]).unwrap();
                client
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 6\r\n\r\na")
                    .unwrap();
                if stalled {
                    thread::sleep(Duration::from_millis(500));
                } else {
                    for byte in b"bcdef" {
                        thread::sleep(Duration::from_millis(80));
                        client.write_all(&[*byte]).unwrap();
                    }
                }
            });
            let mut response = agent
                .get(url)
                .config()
                .https_only(false)
                .build()
                .call()
                .unwrap();
            let data = response.body_mut().read_to_string();
            writer.join().unwrap();
            if stalled {
                assert!(matches!(data, Err(ureq::Error::Timeout(_))));
            } else {
                assert_eq!(data.unwrap(), "abcdef");
            }
        }
    }

    #[test]
    fn rejects_truncated_appended_and_modified_files() {
        let pin = Pin {
            bytes: 3,
            sha256: hex::encode(Sha256::digest(b"abc")),
        };
        assert_eq!(pin.read(&b"abc"[..]).unwrap(), b"abc");
        for input in ["ab", "abcd", "xyz"] {
            assert!(pin.read(input.as_bytes()).is_err());
        }
    }

    #[test]
    fn stage_only_regular_files_of_the_pinned_size() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("model");
        let dest = dir.path().join("workspace/voice/staged");
        let link = dir.path().join("link");
        let asset = Asset {
            name: "model".into(),
            url: String::new(),
            wheel: None,
            pin: Pin {
                bytes: 3,
                sha256: hex::encode(Sha256::digest(b"abc")),
            },
        };
        let mut appended = Vec::new();
        assert!(asset.copy_pinned(&b"abcdef"[..], &mut appended).is_err());
        assert_eq!(appended.len(), 4);
        fs::write(&source, b"abcd").unwrap();
        assert!(asset.stage(&source, &dest).is_err());
        fs::write(&source, b"abc").unwrap();
        std::os::unix::fs::symlink(&source, &link).unwrap();
        assert!(asset.stage(&link, &dest).is_err());
        assert!(asset.stage(dir.path(), &dest).is_err());
        assert!(!dest.exists());
        asset.stage(&source, &dest).unwrap();
        assert_eq!(asset.read(&dest).unwrap(), b"abc");
    }

    #[test]
    fn only_follow_model_downloads_to_the_pinned_host_or_its_cdn() {
        assert!(model_location("/api/resolve-cache/models/file").is_ok());
        assert!(model_location("https://us.aws.cdn.hf.co/file?x=y").is_ok());
        for url in [
            "//localhost",
            "https://cdn.hf.co.evil.example",
            "http://us.aws.cdn.hf.co",
            "https://localhost/",
            "https://evil@us.aws.cdn.hf.co/",
        ] {
            assert!(model_location(url).is_err());
        }
    }

    #[test]
    fn manifest_has_complete_profiles() {
        for id in [
            Speech::MoonshineSmall,
            Speech::MoonshineTiny,
            Speech::Parakeet,
        ] {
            let pack = Pack::at(id, Path::new("/test")).unwrap();
            assert_eq!(
                pack.files.len(),
                if id == Speech::Parakeet { 14 } else { 10 }
            );
            for (asset, _) in pack.files {
                assert!(asset.url.starts_with("https://"));
                assert_eq!(asset.pin.sha256.len(), 64);
                assert!(asset.pin.bytes > 0);
            }
        }
    }
}
