//! `cargo xtask <cmd>`: build helpers that keep every third-party version in
//! `components.lock.toml`.
//!
//! * `lock-env`                 print `KEY='value'` shell lines for the whole lockfile
//! * `lock-get <dotted.key>`    print one value
//! * `fetch <component> <dest>` download `<component>.url`, verify `<component>.sha256`
//! * `sha256 <file>`            print a file's sha256
//! * `set-alpine-packages <file>` replace the generated `[alpine.packages]` block
//!   with `name=version` lines from `<file>`
//! * `check-pins`               fail if artifact URLs/versions appear outside the lockfile

use std::collections::BTreeMap;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{bail, Context, Result};
use sha2::{Digest, Sha256};

const LOCKFILE: &str = "components.lock.toml";
const BEGIN_PKGS: &str = "# BEGIN generated alpine.packages";
const END_PKGS: &str = "# END generated alpine.packages";

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let root = repo_root()?;
    match args
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .as_slice()
    {
        ["lock-env"] => {
            let lock = load_lock(&root)?;
            for (k, v) in flatten(&lock) {
                println!("{k}={}", shell_quote(&v));
            }
        }
        ["lock-get", key] => {
            let lock = load_lock(&root)?;
            println!("{}", lookup(&lock, key)?);
        }
        ["fetch", component, dest] => {
            let lock = load_lock(&root)?;
            let url = lookup(&lock, &format!("{component}.url"))?;
            let sha = lookup(&lock, &format!("{component}.sha256"))?;
            fetch(&root, &url, &sha, Path::new(dest))?;
        }
        ["sha256", file] => println!("{}", sha256_file(Path::new(file))?),
        ["set-alpine-packages", file] => set_alpine_packages(&root, Path::new(file))?,
        ["check-pins"] => check_pins(&root)?,
        ["grype-config"] => print!("{}", grype_config(&root, &today()?)?),
        _ => bail!(
            "usage: xtask lock-env | lock-get <key> | fetch <component> <dest> | sha256 <file> \
             | set-alpine-packages <file> | check-pins | grype-config"
        ),
    }
    Ok(())
}

fn repo_root() -> Result<PathBuf> {
    let here = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let root = here
        .parent()
        .context("xtask has no parent dir")?
        .to_path_buf();
    Ok(root)
}

fn load_lock(root: &Path) -> Result<toml::Table> {
    let p = root.join(LOCKFILE);
    let s = fs::read_to_string(&p).with_context(|| format!("reading {}", p.display()))?;
    s.parse::<toml::Table>()
        .with_context(|| format!("parsing {}", p.display()))
}

/// Flatten to `SECTION_SUB_KEY -> value`. Arrays join with spaces; the
/// `alpine.packages` table becomes `ALPINE_PACKAGES='a=1 b=2'`.
fn flatten(t: &toml::Table) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    fn walk(prefix: &str, v: &toml::Value, out: &mut BTreeMap<String, String>) {
        let key = prefix.replace(['.', '-'], "_").to_ascii_uppercase();
        match v {
            toml::Value::Table(t)
                if prefix.ends_with("packages") || prefix.ends_with("build_tools") =>
            {
                let s = t
                    .iter()
                    .map(|(k, v)| format!("{k}={}", scalar(v)))
                    .collect::<Vec<_>>()
                    .join(" ");
                out.insert(key, s);
            }
            toml::Value::Table(t) => {
                for (k, v) in t {
                    let p = if prefix.is_empty() {
                        k.clone()
                    } else {
                        format!("{prefix}.{k}")
                    };
                    walk(&p, v, out);
                }
            }
            toml::Value::Array(a) => {
                out.insert(key, a.iter().map(scalar).collect::<Vec<_>>().join(" "));
            }
            other => {
                out.insert(key, scalar(other));
            }
        }
    }
    for (k, v) in t {
        walk(k, v, &mut out);
    }
    out
}

fn scalar(v: &toml::Value) -> String {
    match v {
        toml::Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

fn lookup(t: &toml::Table, key: &str) -> Result<String> {
    let mut cur: &toml::Value = t
        .get(key.split('.').next().unwrap_or_default())
        .with_context(|| format!("{key} not in {LOCKFILE}"))?;
    for part in key.split('.').skip(1) {
        cur = cur
            .get(part)
            .with_context(|| format!("{key} not in {LOCKFILE}"))?;
    }
    Ok(scalar(cur))
}

fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

pub fn sha256_file(p: &Path) -> Result<String> {
    let mut f = fs::File::open(p).with_context(|| format!("opening {}", p.display()))?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(hex::encode(h.finalize()))
}

/// Download into `build/cache/<sha256>` once, verify, then copy to `dest`.
fn fetch(root: &Path, url: &str, sha: &str, dest: &Path) -> Result<()> {
    if sha.len() != 64 || !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
        bail!("lockfile sha256 for {url} is not a hex sha256: {sha:?}");
    }
    let cache = root.join("build/cache");
    fs::create_dir_all(&cache)?;
    let cached = cache.join(sha);
    if !cached.exists() || sha256_file(&cached)? != sha {
        let part = cache.join(format!("{sha}.part"));
        eprintln!("fetch {url}");
        let st = Command::new("curl")
            .args(["-fL", "--retry", "3", "--proto", "=https", "-sS", "-o"])
            .arg(&part)
            .arg(url)
            .status()
            .context("running curl")?;
        if !st.success() {
            bail!("download failed: {url}");
        }
        let got = sha256_file(&part)?;
        if got != sha {
            let _ = fs::remove_file(&part);
            bail!("sha256 mismatch for {url}: lockfile {sha}, downloaded {got}");
        }
        fs::rename(&part, &cached)?;
    }
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::copy(&cached, dest).with_context(|| format!("copying to {}", dest.display()))?;
    Ok(())
}

/// Renovate's marker for the kernel (`.github/renovate.json` matches it on the
/// line right above `version`), rewritten with the block on every lock-guest.
fn kernel_renovate(branch: &str, pkg: &str) -> String {
    format!(
        "# renovate: datasource=repology depName=alpine_{}/{pkg} versioning=loose",
        branch.replace('.', "_")
    )
}

fn set_alpine_packages(root: &Path, list: &Path) -> Result<()> {
    let mut pkgs = BTreeMap::new();
    let mut kernel = None;
    let mut build = BTreeMap::new();
    let mut srcbuild = BTreeMap::new();
    for line in fs::read_to_string(list)?.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (n, v) = line
            .split_once('=')
            .with_context(|| format!("bad package line {line:?}"))?;
        if let Some(k) = n.strip_prefix("kernel:") {
            kernel = Some((k.to_string(), v.to_string()));
        } else if let Some(b) = n.strip_prefix("build:") {
            build.insert(b.to_string(), v.to_string());
        } else if let Some(b) = n.strip_prefix("srcbuild:") {
            srcbuild.insert(b.to_string(), v.to_string());
        } else {
            pkgs.insert(n.to_string(), v.to_string());
        }
    }
    if pkgs.is_empty() {
        bail!("no packages in {}", list.display());
    }
    let (kpkg, kver) = kernel.context("resolver output has no kernel:<pkg>=<version> line")?;
    let p = root.join(LOCKFILE);
    let text = fs::read_to_string(&p)?;
    let branch = text
        .parse::<toml::Table>()
        .ok()
        .and_then(|t| Some(t.get("alpine")?.get("branch")?.as_str()?.to_string()))
        .context("lockfile has no alpine.branch")?;
    let marker = kernel_renovate(&branch, &kpkg);
    let (head, rest) = text
        .split_once(BEGIN_PKGS)
        .context("lockfile has no BEGIN alpine.packages marker")?;
    let (_, tail) = rest
        .split_once(END_PKGS)
        .context("lockfile has no END alpine.packages marker")?;
    let mut block =
        format!("{BEGIN_PKGS} (make lock-guest; do not edit by hand)\n[alpine.packages]\n");
    for (n, v) in &pkgs {
        block.push_str(&format!("{} = \"{v}\"\n", toml_key(n)));
    }
    block.push_str(&format!(
        "\n[alpine.kernel]\npackage = \"{kpkg}\"\n{marker}\nversion = \"{kver}\"\n"
    ));
    block.push_str("\n# Build-container tools (not shipped, except busybox-static as the initramfs shell)\n[alpine.build_tools]\n");
    for (n, v) in &build {
        block.push_str(&format!("{} = \"{v}\"\n", toml_key(n)));
    }
    if !srcbuild.is_empty() {
        block.push_str("\n# Tools for building the third-party components from source (`make third-party`; not shipped)\n[alpine.source_build_tools]\n");
        for (n, v) in &srcbuild {
            block.push_str(&format!("{} = \"{v}\"\n", toml_key(n)));
        }
    }
    let new = format!("{head}{block}{END_PKGS}{tail}");
    new.parse::<toml::Table>()
        .context("generated lockfile does not parse")?;
    fs::write(&p, new)?;
    eprintln!("wrote {} packages to {LOCKFILE}", pkgs.len());
    Ok(())
}

fn toml_key(k: &str) -> String {
    if k.chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        k.to_string()
    } else {
        format!("\"{k}\"")
    }
}

/// Guard the "versions only in the lockfile" rule: artifact download hosts
/// and pinned-version strings must not appear in tracked source files.
fn check_pins(root: &Path) -> Result<()> {
    let needles = [
        "download.docker.com",
        "dl-cdn.alpinelinux.org",
        "github.com/containers/gvisor-tap-vsock/releases",
        "github.com/docker/compose/releases",
        "github.com/docker/buildx/releases",
        "github.com/docker/docker-credential-helpers/releases",
        // Source builds (third_party/): toolchain, release archives, aports.
        "go.dev/dl/",
        "/archive/refs/tags/",
        "gitlab.alpinelinux.org/alpine/aports",
        "raw.githubusercontent.com/alpinelinux/aports",
        "proxy.golang.org",
    ];
    let out = Command::new("git")
        .args(["ls-files", "-co", "--exclude-standard"])
        .current_dir(root)
        .output()
        .context("git ls-files")?;
    let mut bad = Vec::new();
    for f in String::from_utf8_lossy(&out.stdout).lines() {
        if f == LOCKFILE || f.starts_with("docs/") || f.ends_with(".md") || f == "xtask/src/main.rs"
        {
            continue;
        }
        let Ok(body) = fs::read_to_string(root.join(f)) else {
            continue;
        };
        for n in needles {
            if body.contains(n) {
                bad.push(format!("{f}: contains {n:?}"));
            }
        }
    }
    if !bad.is_empty() {
        bail!(
            "third-party artifact references outside {LOCKFILE}:\n  {}",
            bad.join("\n  ")
        );
    }
    let stale = stale_urls(&load_lock(root)?);
    if !stale.is_empty() {
        bail!(
            "{LOCKFILE}: url does not match version (a Renovate bump changes only `version`; \
             refresh url, sha256 and commit as in third_party/README.md, Updating):\n  {}",
            stale.join("\n  ")
        );
    }
    eprintln!("check-pins: ok");
    Ok(())
}

/// Entries whose download URL does not contain their `version`. Renovate
/// bumps only `version`, so this turns its PR into a loud to-do instead of a
/// build that silently fetches the old archive. Entries whose URL carries no
/// version by design (`src.busybox`, pinned to an aports commit) are skipped.
fn stale_urls(lock: &toml::Table) -> Vec<String> {
    let mut out = Vec::new();
    let mut check = |name: String, t: &toml::Table| {
        let Some(v) = t.get("version").and_then(|v| v.as_str()) else {
            return;
        };
        let mut urls: Vec<&str> = t.get("url").and_then(|u| u.as_str()).into_iter().collect();
        for (_, sub) in t {
            if let Some(u) = sub
                .as_table()
                .and_then(|s| s.get("url"))
                .and_then(|u| u.as_str())
            {
                urls.push(u);
            }
        }
        for u in urls {
            if !u.contains(v) {
                out.push(format!("[{name}] version {v}, url {u}"));
            }
        }
    };
    for (k, v) in lock {
        let Some(t) = v.as_table() else { continue };
        match k.as_str() {
            "src" => {
                for (n, sub) in t {
                    if n == "busybox" {
                        continue;
                    }
                    if let Some(st) = sub.as_table() {
                        check(format!("src.{n}"), st);
                    }
                }
            }
            "go_toolchain" | "docker_credential_osxkeychain" => check(k.clone(), t),
            _ => {}
        }
    }
    out
}

fn today() -> Result<String> {
    let out = Command::new("date").args(["-u", "+%Y-%m-%d"]).output()?;
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Turn non-expired `security/triage.toml` entries into a grype config with
/// ignore rules. Expired entries are reported and NOT ignored, so the scan
/// fails until someone re-reviews them.
fn grype_config(root: &Path, today: &str) -> Result<String> {
    #[derive(serde::Deserialize)]
    struct Finding {
        component: String,
        id: String,
        reason: String,
        reviewer: String,
        expires: String,
        /// Optional: narrow the rule to this exact package version / type
        /// (grype's `package.version` / `package.type`), so a triage entry
        /// for a patched copy cannot hide some other copy of the package.
        #[serde(default)]
        version: Option<String>,
        #[serde(default, rename = "type")]
        kind: Option<String>,
    }
    #[derive(serde::Deserialize, Default)]
    struct Triage {
        #[serde(default)]
        finding: Vec<Finding>,
    }
    let text = fs::read_to_string(root.join("security/triage.toml"))?;
    let t: Triage = toml::from_str(&text).context("parsing security/triage.toml")?;
    let mut out = String::from(
        "# generated by `cargo xtask grype-config` from security/triage.toml\nignore:\n",
    );
    let mut n = 0;
    for f in t.finding {
        if f.reason.trim().is_empty() || f.reviewer.trim().is_empty() {
            bail!(
                "triage entry {} for {} needs a reason and a reviewer",
                f.id,
                f.component
            );
        }
        if f.expires.as_str() < today {
            eprintln!(
                "triage: {} ({}) expired on {}; not ignored",
                f.id, f.component, f.expires
            );
            continue;
        }
        out.push_str(&format!(
            "  - vulnerability: {}\n    package:\n      name: {}\n",
            f.id, f.component
        ));
        if let Some(v) = &f.version {
            out.push_str(&format!("      version: {v}\n"));
        }
        if let Some(k) = &f.kind {
            out.push_str(&format!("      type: {k}\n"));
        }
        n += 1;
    }
    if n == 0 {
        out = String::from(
            "# generated by `cargo xtask grype-config`: no active triage entries\nignore: []\n",
        );
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stale_url_is_reported() {
        let lock: toml::Table = r#"
[go_toolchain]
version = "1.27.1"
darwin_arm64 = { url = "https://x/go1.26.10.darwin-arm64.tar.gz", sha256 = "0" }
[src.runc]
version = "1.5.2"
url = "https://x/archive/refs/tags/v1.5.2.tar.gz"
[src.busybox]
version = "1.37.0-r31"
url = "https://x/aports/raw/abc/main/busybox/APKBUILD"
"#
        .parse()
        .unwrap();
        let s = stale_urls(&lock);
        assert_eq!(s.len(), 1, "{s:?}");
        assert!(s[0].starts_with("[go_toolchain] version 1.27.1"));
    }

    #[test]
    fn the_real_lockfile_is_consistent() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        assert!(stale_urls(&load_lock(root).unwrap()).is_empty());
    }

    #[test]
    fn kernel_keeps_its_renovate_marker() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let text = fs::read_to_string(root.join(LOCKFILE)).unwrap();
        let lock = load_lock(root).unwrap();
        let k = lock["alpine"]["kernel"].as_table().unwrap();
        let marker = kernel_renovate(
            lock["alpine"]["branch"].as_str().unwrap(),
            k["package"].as_str().unwrap(),
        );
        let version = format!("version = \"{}\"", k["version"].as_str().unwrap());
        assert!(
            text.contains(&format!("{marker}\n{version}")),
            "missing: {marker}"
        );
    }

    #[test]
    fn flatten_and_lookup() {
        let t: toml::Table = r#"
            schema = 1
            [alpine]
            branch = "3.24"
            minirootfs = { url = "https://x/y.tgz", sha256 = "ab" }
            [alpine.packages]
            busybox = "1.37.0-r31"
            linux-virt = "6.18.60-r0"
            [alpine.source_build_tools]
            build-base = "0.5-r3"
            [docker_engine]
            version = "29.0.0"
            [src.runc]
            go_get = ["golang.org/x/net@v0.62.0", "github.com/moby/sys/user@v0.4.1"]
        "#
        .parse()
        .unwrap();
        let f = flatten(&t);
        assert_eq!(f["ALPINE_BRANCH"], "3.24");
        assert_eq!(f["ALPINE_MINIROOTFS_URL"], "https://x/y.tgz");
        assert_eq!(
            f["ALPINE_PACKAGES"],
            "busybox=1.37.0-r31 linux-virt=6.18.60-r0"
        );
        assert_eq!(f["DOCKER_ENGINE_VERSION"], "29.0.0");
        assert_eq!(f["ALPINE_SOURCE_BUILD_TOOLS"], "build-base=0.5-r3");
        assert_eq!(
            f["SRC_RUNC_GO_GET"],
            "golang.org/x/net@v0.62.0 github.com/moby/sys/user@v0.4.1"
        );
        assert_eq!(f["SCHEMA"], "1");
        assert_eq!(lookup(&t, "alpine.minirootfs.sha256").unwrap(), "ab");
        assert!(lookup(&t, "alpine.nope").is_err());
    }

    #[test]
    fn triage_to_grype() {
        let tmp = std::env::temp_dir().join(format!("xtask-triage-{}", std::process::id()));
        fs::create_dir_all(tmp.join("security")).unwrap();
        fs::write(
            tmp.join("security/triage.toml"),
            r#"
[[finding]]
component = "linux-virt"
id = "CVE-2026-1111"
reason = "driver not built"
reviewer = "bytekat"
expires = "2027-01-01"

[[finding]]
component = "busybox"
id = "CVE-2025-2222"
reason = "applet not shipped"
reviewer = "bytekat"
expires = "2026-01-01"

[[finding]]
component = "busybox"
id = "CVE-2025-3333"
reason = "fixed by our patch"
reviewer = "bytekat"
expires = "2027-01-01"
version = "1.37.0-r31"
type = "apk"
"#,
        )
        .unwrap();
        let y = grype_config(&tmp, "2026-11-06").unwrap();
        assert!(y.contains("vulnerability: CVE-2026-1111"));
        assert!(
            !y.contains("CVE-2025-2222"),
            "expired entries are not ignored"
        );
        assert!(y.contains(
            "  - vulnerability: CVE-2025-3333\n    package:\n      name: busybox\n      version: 1.37.0-r31\n      type: apk\n"
        ));
        fs::remove_dir_all(&tmp).unwrap();
    }

    #[test]
    fn quoting() {
        assert_eq!(shell_quote("a'b"), "'a'\\''b'");
        assert_eq!(toml_key("linux-virt"), "linux-virt");
        assert_eq!(toml_key("so:libc.musl"), "\"so:libc.musl\"");
    }
}
