//! Writes the list of chosen packages, with why each was installed.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt, fchown};
use std::path::{Path, PathBuf};

use crate::Failure;
use crate::clean::clean;
use crate::error::Error;
use crate::import::{self, Paths};
use crate::store::Store;
use crate::system;
use crate::why::{self, Dated};

/// What the list needs to ask the computer.
pub trait Computer {
    /// What `/etc/os-release` holds, or nothing if it is not there.
    fn os_release(&self) -> Result<String, Error>;
    /// The chosen packages, and what `apt-cache policy` says about the
    /// repositories.
    fn manual_and_sources(&self) -> Result<(BTreeSet<String>, String), Error>;
    /// What `apt-cache policy` says about the packages.
    fn policy(&self, names: &[&str]) -> Result<String, Error>;
    /// The computer's own architecture.
    fn architecture(&self) -> Result<String, Error>;
}

/// What `/etc/os-release` says. `None` is unknown.
#[derive(Debug, Default, PartialEq)]
pub struct System {
    pub name: Option<String>,
    pub release: Option<String>,
    pub codename: Option<String>,
}

/// A repository, as apt shows it.
#[derive(Debug, Clone, PartialEq)]
pub struct Place {
    pub address: String,
    pub suite: String,
}

/// Where apt could get a package.
#[derive(Debug, Default, PartialEq)]
pub struct Origin {
    /// Some version is in a repository that counts as Ubuntu's.
    pub ubuntu: bool,
    /// Of the installed version's repository, else of any other.
    pub place: Option<Place>,
    /// Set if the installed version is in a listed repository, and in none of
    /// Ubuntu's.
    pub elsewhere: Option<Place>,
}

/// One package of the list.
#[derive(Debug)]
pub struct Item {
    /// As `apt-mark` names it: with the architecture if that is not the
    /// computer's own.
    pub name: String,
    pub origin: Origin,
    /// The latest recorded install.
    pub latest: Option<Dated>,
    pub note: Option<String>,
}

/// Why there is no list of the original packages to leave out.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Unlisted {
    /// The installer left none.
    Missing,
    /// Its folder may not be searched, so it may or may not be there.
    Hidden,
}

/// What a `release` line of a repository says.
#[derive(Debug, Default, Clone, Copy)]
pub struct Repository {
    /// It counts as Ubuntu's.
    pub counts: bool,
    /// It counts, and is the release's main suite.
    pub main: bool,
    /// It is Ubuntu Pro's.
    pub pro: bool,
}

/// How many links are followed to the file that is written.
const MAX_LINKS: u32 = 40;

/// How many names are tried for the temporary file.
const MAX_NAMES: u32 = 100;

/// The value of an `os-release` line, without its quotes. An empty one is
/// unknown.
fn unquote(value: &str) -> Option<String> {
    let value = value.trim();
    let quoted = |quote| value.strip_prefix(quote)?.strip_suffix(quote);
    let value = match (quoted('"'), quoted('\'')) {
        (Some(inside), _) => {
            let mut plain = String::new();
            let mut chars = inside.chars();
            while let Some(c) = chars.next() {
                match c {
                    '\\' => plain.extend(chars.next()),
                    _ => plain.push(c),
                }
            }
            plain
        }
        (None, Some(inside)) => inside.to_string(),
        (None, None) => value.to_string(),
    };
    Some(value).filter(|value| !value.is_empty())
}

fn system_of(os_release: &str) -> System {
    let mut system = System::default();
    for (key, value) in os_release.lines().filter_map(|line| line.split_once('=')) {
        match key {
            "NAME" => system.name = unquote(value),
            "VERSION_ID" => system.release = unquote(value),
            "UBUNTU_CODENAME" => system.codename = unquote(value),
            _ => {}
        }
    }
    system
}

/// A line of `apt-cache policy` that names a source: its priority, then the
/// source.
fn described(line: &str) -> Option<&str> {
    let (priority, described) = line.trim().split_once(' ')?;
    priority.parse::<i64>().ok()?;
    Some(described.trim())
}

/// What the fields of a `release` line say, for the release `codename`.
fn released(release: &str, codename: &str) -> Repository {
    let field = |key: &str| {
        release
            .split(',')
            .filter_map(|field| field.split_once('='))
            .find_map(|(name, value)| (name == key).then_some(value))
    };
    let origin = field("o").unwrap_or_default();
    let archive = field("a").unwrap_or_default();
    // An older release and the debug symbols say `o=Ubuntu` too, and their
    // packages would not install.
    let counts = origin == "Ubuntu"
        && field("v").is_some_and(|version| !version.is_empty())
        && field("n") == Some(codename)
        && !archive.ends_with("-proposed");
    Repository {
        counts,
        main: counts && archive == codename,
        pro: origin.starts_with("UbuntuESM"),
    }
}

/// The repositories of `apt-cache policy` without names, by how apt describes
/// each.
fn repositories(policy: &str, codename: &str) -> BTreeMap<String, Repository> {
    let mut repositories = BTreeMap::<String, Repository>::new();
    let mut current = None;
    for line in policy
        .lines()
        .take_while(|&line| line != "Pinned packages:")
    {
        if let Some(release) = line.trim_start().strip_prefix("release ") {
            let Some(repository) = current.and_then(|name: &str| repositories.get_mut(name)) else {
                continue;
            };
            let said = released(release, codename);
            repository.counts |= said.counts;
            repository.main |= said.main;
            repository.pro |= said.pro;
        } else if let Some(name) = described(line) {
            repositories.entry(name.to_string()).or_default();
            current = Some(name);
        }
    }
    repositories
}

/// The address and suite of a source as apt describes it: `ADDRESS SUITE/PART
/// ARCH Packages`, or `ADDRESS FOLDER/ Packages` without parts.
fn place(described: &str) -> Place {
    let rest = described.strip_suffix(" Packages").unwrap_or(described);
    let (before, last) = rest.rsplit_once(' ').unwrap_or((rest, ""));
    let (address, suite) = if last.ends_with('/') {
        (before, last)
    } else {
        let (address, part) = before.rsplit_once(' ').unwrap_or((before, ""));
        (
            address,
            part.rsplit_once('/').map_or(part, |(suite, _)| suite),
        )
    };
    Place {
        address: address.to_string(),
        suite: suite.to_string(),
    }
}

/// The sources of one package's versions.
#[derive(Default)]
struct Offers<'a> {
    installed: Vec<&'a str>,
    all: Vec<&'a str>,
}

/// The origin of each package that `apt-cache policy` with names has a block
/// for.
fn origins(policy: &str, repositories: &BTreeMap<String, Repository>) -> BTreeMap<String, Origin> {
    let mut packages = BTreeMap::<&str, Offers>::new();
    let mut name = None;
    let mut installed = false;
    for line in policy.lines() {
        if !line.starts_with(' ') {
            name = line.strip_suffix(':');
            if let Some(name) = name {
                packages.entry(name).or_default();
            }
        } else if line.starts_with(" *** ") {
            installed = true;
        } else if line
            .strip_prefix("     ")
            .is_some_and(|version| !version.starts_with(' '))
        {
            installed = false;
        // A source is indented by at least 7 spaces.
        } else if line.starts_with("       ")
            && let Some(source) = described(line)
            && source != "/var/lib/dpkg/status"
            && let Some(offers) = name.and_then(|name| packages.get_mut(name))
        {
            offers.all.push(source);
            if installed {
                offers.installed.push(source);
            }
        }
    }
    packages
        .into_iter()
        .map(|(name, offers)| (name.to_string(), origin(&offers, repositories)))
        .collect()
}

fn origin(offers: &Offers, repositories: &BTreeMap<String, Repository>) -> Origin {
    let is = |source: &&str, what: fn(Repository) -> bool| {
        repositories.get(*source).copied().is_some_and(what)
    };
    let counts = |source: &&str| is(source, |repository| repository.counts);
    let known = |source: &&str| counts(source) || is(source, |repository| repository.pro);
    let installed = offers.installed.first();
    Origin {
        ubuntu: offers.all.iter().any(counts),
        place: installed.or(offers.all.first()).map(|source| place(source)),
        elsewhere: installed
            .filter(|_| !offers.installed.iter().any(known))
            .map(|source| place(source)),
    }
}

/// The names in the installer's list of the original packages, as `apt-mark`
/// would give them. One whose status says it is not installed did not come with
/// the system.
fn originals(status: &str, native: &str) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    for stanza in status.split("\n\n") {
        let field = |key| stanza.lines().find_map(|line| line.strip_prefix(key));
        let Some(name) = field("Package: ") else {
            continue;
        };
        // Such as `install ok installed`: the last word is the state.
        if field("Status: ")
            .and_then(|status| status.split_whitespace().last())
            .is_some_and(|state| !system::INSTALLED.contains(&state))
        {
            continue;
        }
        match field("Architecture: ").filter(|&arch| arch != native && arch != "all") {
            Some(arch) => names.insert(format!("{name}:{arch}")),
            None => names.insert(name.to_string()),
        };
    }
    names
}

/// Whether the package may not suit another computer: a boot loader the list
/// knows, a kernel, or an installer. Installing `ubiquity` removes the usual
/// UEFI boot loader, and `nullboot` declares no conflict but can leave apt
/// failing.
fn tied(name: &str) -> bool {
    let name = name.split_once(':').map_or(name, |(name, _)| name);
    ["grub", "systemd-boot", "ubiquity", "oem-config"]
        .iter()
        .any(|start| name.starts_with(start))
        || matches!(
            name,
            "shim"
                | "shim-signed"
                | "refind"
                | "boot-managed-by-snapd"
                | "nullboot"
                | "efibootguard"
                | "extlinux"
                | "dell-recovery-bootloader"
                | "ostree-boot"
                | "palo"
                | "flash-kernel"
                | "u-boot-menu"
        )
        || (name.starts_with("linux-") && !matches!(name, "linux-libc-dev" | "linux-firmware"))
}

/// The latest install of a package, as one line.
fn record(latest: Option<&Dated>) -> String {
    let Some(row) = latest else {
        return "No install recorded.".to_string();
    };
    let came = if row.install.automatic == Some(true) {
        "came along with: "
    } else {
        ""
    };
    why::diary_line(row, came, row.install.failed == Some(true))
}

fn shown(place: &Place) -> String {
    format!("{} {}", clean(&place.address), clean(&place.suite))
}

/// The lines of a package that is commented out, with its address if it has
/// one to show.
fn commented(item: &Item, with_address: bool) -> Vec<String> {
    let mut name = format!("# {}", clean(&item.name));
    if with_address {
        let place = item.origin.place.as_ref().map(shown);
        let place = place.as_deref().unwrap_or("no repository known");
        name = format!("{name} ({place})");
    }
    let mut lines = vec![name, format!("#   {}", record(item.latest.as_ref()))];
    lines.extend(
        item.note
            .as_deref()
            .map(|note| format!("#   Note: {}", clean(note))),
    );
    // Without a version in Ubuntu there is none to install instead.
    if item.origin.ubuntu {
        lines.extend(
            item.origin
                .elsewhere
                .as_ref()
                .map(|from| format!("#   {}", installed_from(from))),
        );
    }
    lines
}

fn installed_from(from: &Place) -> String {
    format!(
        "Installed here from {}. Without that source, this installs Ubuntu's version.",
        shown(from)
    )
}

/// The commands that make apt find packages of these architectures.
fn adding(architectures: &BTreeSet<String>) -> Vec<String> {
    let mut lines: Vec<String> = architectures
        .iter()
        .map(|arch| format!("#   sudo dpkg --add-architecture {arch}"))
        .collect();
    lines.push("#   sudo apt update".to_string());
    lines
}

/// The heading of a part that may hold some packages of other architectures.
fn with_architectures(heading: &str, architectures: &BTreeSet<String>) -> Vec<String> {
    let mut lines = vec![heading.to_string()];
    if !architectures.is_empty() {
        lines.push(
            "# Some are for another architecture. Before installing those, also run:".to_string(),
        );
        lines.extend(adding(architectures));
    }
    lines
}

/// The name as the command takes it. apt reads `NAME+` as a request to install
/// `NAME`, and `NAME-` as one to remove it, if it finds no package of the whole
/// name. With its architecture after it, the name ends in neither.
fn typed(name: &str) -> String {
    let name = clean(name);
    if name.ends_with(['+', '-']) {
        format!("{name}:native")
    } else {
        name
    }
}

/// The list. Every line that is not a package to install is empty or starts
/// with `#`, and every text from outside is made one line by [`clean`].
fn render(system: &System, items: &[Item], unlisted: Option<Unlisted>) -> String {
    let mut lines = Vec::new();
    lines.extend(unlisted.map(|unlisted| {
        let why = match unlisted {
            Unlisted::Missing => "is missing",
            Unlisted::Hidden => "could not be looked for",
        };
        format!(
            "# May include packages that came with the system: its list of original packages {why}."
        )
    }));
    let or_unknown = |fact: &Option<String>| fact.as_deref().map_or("unknown".into(), clean);
    lines.push(format!(
        "# Made by why-installed on {} {}. Use it on the same release:",
        or_unknown(&system.name),
        or_unknown(&system.release)
    ));
    lines.push(
        "# If a name is not found, apt installs nothing. A renamed package is installed under its \
         new name."
            .to_string(),
    );
    lines.push(
        "# Install: sudo apt update && sudo apt install $(grep -v '^#' THIS_FILE)".to_string(),
    );

    let mut sorted: Vec<&Item> = items.iter().collect();
    sorted.sort_by(|one, other| one.name.cmp(&other.name));
    let (mut to_this, mut foreign, mut elsewhere) = (Vec::new(), Vec::new(), Vec::new());
    // Of each commented part.
    let [mut tied_to, mut foreign_to, mut elsewhere_to] = <[BTreeSet<String>; 3]>::default();
    for item in sorted {
        let arch = item.name.split_once(':').map(|(_, arch)| clean(arch));
        if tied(&item.name) {
            tied_to.extend(arch);
            to_this.extend(commented(item, !item.origin.ubuntu));
        } else if !item.origin.ubuntu {
            elsewhere_to.extend(arch);
            elsewhere.extend(commented(item, true));
        } else if let Some(arch) = arch {
            foreign_to.insert(arch);
            foreign.extend(commented(item, false));
        } else {
            lines.push(String::new());
            lines.push(format!("# {}", record(item.latest.as_ref())));
            lines.extend(
                item.note
                    .as_deref()
                    .map(|note| format!("# Note: {}", clean(note))),
            );
            lines.extend(
                item.origin
                    .elsewhere
                    .as_ref()
                    .map(|from| format!("# {}", installed_from(from))),
            );
            lines.push(typed(&item.name));
        }
    }

    let mut part = |heading: Vec<String>, packages: Vec<String>| {
        if !packages.is_empty() {
            lines.push(String::new());
            lines.extend(heading);
            lines.extend(packages);
        }
    };
    part(
        with_architectures(
            "# May not suit another computer: boot, kernel and installer packages.",
            &tied_to,
        ),
        to_this,
    );
    let mut heading =
        vec!["# For another architecture. First run these, then install them by name:".to_string()];
    heading.extend(adding(&foreign_to));
    part(heading, foreign);
    part(
        with_architectures(
            "# Not found in this computer's lists of Ubuntu packages. Add the source first, if \
             one is shown.",
            &elsewhere_to,
        ),
        elsewhere,
    );
    lines.into_iter().map(|line| line + "\n").collect()
}

/// The mode to set on the temporary file, if one has to be. `existing` is that
/// of the file to be replaced, and `new` what the temporary one has. A file system
/// without permissions refuses a change.
fn mode_to_set(existing: Option<u32>, new: u32) -> Option<u32> {
    match existing {
        Some(kept) => Some(kept & 0o7777).filter(|&kept| kept != new),
        None => (new & 0o600 != 0o600).then_some(0o600),
    }
}

/// The file that the path leads to through its links, which need not be there.
fn follow(path: &Path) -> io::Result<PathBuf> {
    let mut path = path.to_path_buf();
    for _ in 0..MAX_LINKS {
        match fs::symlink_metadata(&path) {
            Ok(found) if found.is_symlink() => {
                let to = fs::read_link(&path)?;
                path = path.parent().unwrap_or_else(|| Path::new("")).join(to);
            }
            Ok(_) => return Ok(path),
            Err(cause) if cause.kind() == ErrorKind::NotFound => return Ok(path),
            Err(cause) => return Err(cause),
        }
    }
    Err(io::Error::other("too many links"))
}

/// A new file in the folder that only its owner can read.
fn temporary(folder: &Path) -> io::Result<(PathBuf, File)> {
    let mut taken = io::Error::from(ErrorKind::AlreadyExists);
    for number in 0..MAX_NAMES {
        let path = folder.join(format!(
            ".why-installed-{}-{number}.tmp",
            std::process::id()
        ));
        let opened = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path);
        match opened {
            Ok(file) => return Ok((path, file)),
            Err(cause) if cause.kind() == ErrorKind::AlreadyExists => taken = cause,
            Err(cause) => return Err(cause),
        }
    }
    Err(taken)
}

/// Puts what `content` writes in the place of the file at `path`, whole or not at
/// all.
fn replace(path: &Path, content: impl FnOnce(&mut File) -> io::Result<()>) -> io::Result<()> {
    // Through the links as the system follows them, so that a pipe that is a
    // link such as `/dev/stdout` is seen too.
    match fs::metadata(path) {
        Ok(found) if !found.is_file() => {
            return Err(io::Error::other(
                "it is not a regular file, so it was not replaced",
            ));
        }
        Ok(_) => {}
        Err(cause) if cause.kind() == ErrorKind::NotFound => {}
        Err(cause) => return Err(cause),
    }
    let target = follow(path)?;
    let existing = match fs::metadata(&target) {
        // Renaming would replace a file that may not be written to.
        Ok(found) => {
            OpenOptions::new().write(true).open(&target)?;
            Some(found)
        }
        Err(cause) if cause.kind() == ErrorKind::NotFound => None,
        Err(cause) => return Err(cause),
    };
    let folder = target
        .parent()
        .filter(|folder| !folder.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let (temporary_path, mut file) = temporary(folder)?;
    let done = content(&mut file).and_then(|()| {
        let new = file.metadata()?;
        if let Some(group) = existing.as_ref().map(MetadataExt::gid)
            && group != new.gid()
        {
            fchown(&file, None, Some(group)).map_err(group_refused)?;
        }
        let mode = existing.as_ref().map(MetadataExt::mode);
        if let Some(mode) = mode_to_set(mode, new.mode() & 0o7777) {
            file.set_permissions(fs::Permissions::from_mode(mode))?;
        }
        // A full disk can show only now.
        file.sync_all()?;
        fs::rename(&temporary_path, &target)
    });
    if done.is_err() {
        match fs::remove_file(&temporary_path) {
            // The first failure is the one to tell.
            Ok(()) | Err(_) => {}
        }
    }
    done
}

/// Why a file's group could not be given to the file that replaces it.
fn group_refused(cause: io::Error) -> io::Error {
    if cause.kind() != ErrorKind::PermissionDenied {
        return cause;
    }
    io::Error::new(
        cause.kind(),
        "the file belongs to a group this account may not give a file to, so it was not \
         replaced",
    )
}

fn save(path: &Path, list: &str) -> Result<(), Error> {
    if path.as_os_str().is_empty() {
        return Err(Error::Usage {
            command: "why-installed export --output".to_string(),
            cause: "the name of the file is empty".into(),
        });
    }
    replace(path, |file| file.write_all(list.as_bytes())).map_err(|cause| Error::File {
        path: path.to_path_buf(),
        cause: cause.into(),
    })
}

/// Why the list cannot be made.
fn refused(cause: &str) -> Error {
    Error::Usage {
        command: "why-installed export".to_string(),
        cause: cause.into(),
    }
}

/// The original packages, or why there is no list of them.
fn original(path: &Path, native: &str) -> Result<Result<BTreeSet<String>, Unlisted>, Error> {
    // The newer installer closes its folder to all but root and `adm`.
    if system::hidden(path) {
        return Ok(Err(Unlisted::Hidden));
    }
    let Some(status) = system::read_if_there(path)? else {
        return Ok(Err(Unlisted::Missing));
    };
    let names = originals(&String::from_utf8_lossy(&status), native);
    if names.is_empty() {
        return Err(Error::File {
            path: path.to_path_buf(),
            cause: "it lists no package, so it is damaged".into(),
        });
    }
    Ok(Ok(names))
}

/// The latest recorded install of the package in its architecture.
fn latest(store: &Store, name: &str, native: &str) -> Result<Option<Dated>, Error> {
    let (name, arch) = name.split_once(':').unwrap_or((name, native));
    let history = store
        .history(name)?
        .into_iter()
        .map(|install| why::dated(store, install))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(why::counted(history, Some(arch)).into_iter().next())
}

/// What is known about each chosen package, and about the system.
fn gather(
    store: &Store,
    paths: &Paths,
    computer: &dyn Computer,
) -> Result<(System, Vec<Item>, Option<Unlisted>), Error> {
    let system = system_of(&computer.os_release()?);
    let Some(codename) = system.codename.as_deref() else {
        return Err(refused(
            "/etc/os-release does not say which Ubuntu this is (no UBUNTU_CODENAME), so \
             Ubuntu's packages cannot be told apart, and nothing was written",
        ));
    };
    let (manual, sources) = computer.manual_and_sources()?;
    let repositories = repositories(&sources, codename);
    // Without them every package would look unknown.
    if !repositories.values().any(|repository| repository.main) {
        return Err(refused(
            "apt's lists of this release's Ubuntu packages are missing or incomplete, so \
             nothing was written; run `sudo apt update` and try again",
        ));
    }
    let native = computer.architecture()?;
    let original = original(&paths.installer_status, &native)?;
    let chosen: Vec<&str> = manual
        .iter()
        .filter(|&name| !original.as_ref().is_ok_and(|names| names.contains(name)))
        .map(String::as_str)
        .collect();
    // Without names, apt would answer something else.
    let mut found = if chosen.is_empty() {
        BTreeMap::new()
    } else {
        origins(&computer.policy(&chosen)?, &repositories)
    };
    let mut items = Vec::new();
    for name in chosen {
        let base = name.split_once(':').map_or(name, |(base, _)| base);
        items.push(Item {
            name: name.to_string(),
            // A package without a block is not found, and never left out.
            origin: found.remove(name).unwrap_or_default(),
            latest: latest(store, name, &native)?,
            note: store.note(base)?,
        });
    }
    Ok((system, items, original.err()))
}

/// Writes to standard error. What cannot be written there is dropped: it must
/// never stop the list, and a pipe that broke there would pass in `main` for
/// output that nobody wants any more.
fn say(err: &mut dyn Write, text: &str) {
    match err.write_all(text.as_bytes()) {
        Ok(()) | Err(_) => {}
    }
}

/// Runs `why-installed export`. It first saves what apt's logs and the hook's
/// log say.
///
/// # Errors
///
/// If the database, a program or a file fails, if apt's lists are missing, or
/// if output cannot be written.
pub fn run(
    paths: &Paths,
    output: Option<&Path>,
    computer: &dyn Computer,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Result<u8, Failure> {
    let mut store = Store::open(&paths.database)?;
    let report = import::refresh_to_answer(&mut store, paths)?;
    for warning in &report.warnings {
        say(err, &format!("why-installed: warning: {warning}\n"));
    }
    let (system, items, unlisted) = gather(&store, paths, computer)?;
    // A damaged entry may be the record that is missing.
    if report.skipped > 0 && items.iter().any(|item| item.latest.is_none()) {
        say(err, &import::damaged(report.skipped));
    }
    let list = render(&system, &items, unlisted);
    if let Some(path) = output {
        save(path, &list)?;
    } else {
        out.write_all(list.as_bytes())?;
        out.flush()?;
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::collections::BTreeSet;
    use std::fs;
    use std::io::{self, ErrorKind, Write};
    use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};

    use super::{
        Computer, Item, Origin, Place, System, Unlisted, group_refused, mode_to_set, originals,
        origins, place, render, replace, repositories, run, save, system_of,
    };
    use crate::error::Error;
    use crate::import::Paths;
    use crate::random::Random;
    use crate::scratch::Scratch;
    use crate::store::{Install, Source, Store};
    use crate::why::Dated;

    const SPEC: &str =
        include_str!("../../docs/superpowers/specs/2026-12-29-why-installed-design.md");

    const OS: &str = "PRETTY_NAME=\"Ubuntu 24.04.5 LTS\"\nNAME=\"Ubuntu\"\n\
                      VERSION_ID=\"24.04\"\nUBUNTU_CODENAME=noble\n";

    const MAIN: &str = " 500 http://archive.ubuntu.com/ubuntu noble/main amd64 Packages\n     \
                        release v=24.04,o=Ubuntu,a=noble,n=noble,l=Ubuntu,c=main,b=amd64\n     \
                        origin archive.ubuntu.com\n";

    /// `apt-cache policy` without names, with these repositories.
    fn sources(repositories: &str) -> String {
        format!(
            "Package files:\n 100 /var/lib/dpkg/status\n     release a=now\n{repositories}\
             Pinned packages:\n"
        )
    }

    /// One repository and its release line.
    fn source(described: &str, release: &str) -> String {
        format!(" 500 {described}\n     release {release}\n")
    }

    /// A package's block, from its installed version's sources and another
    /// version's.
    fn block(name: &str, installed: &[&str], other: &[&str]) -> String {
        let listed = |sources: &[&str]| -> String {
            sources
                .iter()
                .map(|source| ["        500 ", source, "\n"].concat())
                .collect()
        };
        let mut block =
            format!("{name}:\n  Installed: 2\n  Candidate: 2\n  Version table:\n *** 2 500\n");
        block += &listed(installed);
        block += "        100 /var/lib/dpkg/status\n";
        if !other.is_empty() {
            block += "     1 500\n";
            block += &listed(other);
        }
        block
    }

    struct Fake {
        os_release: String,
        manual: BTreeSet<String>,
        sources: String,
        packages: String,
        asked: RefCell<Vec<Vec<String>>>,
    }

    impl Fake {
        fn new(manual: &[&str], sources: String, packages: String) -> Fake {
            Fake {
                os_release: OS.to_string(),
                manual: manual.iter().map(ToString::to_string).collect(),
                sources,
                packages,
                asked: RefCell::new(Vec::new()),
            }
        }
    }

    impl Computer for Fake {
        fn os_release(&self) -> Result<String, Error> {
            Ok(self.os_release.clone())
        }
        fn manual_and_sources(&self) -> Result<(BTreeSet<String>, String), Error> {
            Ok((self.manual.clone(), self.sources.clone()))
        }
        fn policy(&self, names: &[&str]) -> Result<String, Error> {
            let names = names.iter().map(ToString::to_string).collect();
            self.asked.borrow_mut().push(names);
            Ok(self.packages.clone())
        }
        fn architecture(&self) -> Result<String, Error> {
            Ok("amd64".to_string())
        }
    }

    /// The sources of a computer in a folder of its own. Its apt log is empty
    /// and its hook log too, so that there is nothing to warn about.
    fn paths(scratch: &Scratch) -> Paths {
        scratch.write("apt/history.log", "");
        Paths {
            apt_logs: scratch.path().join("apt"),
            hook_log: scratch.write("hook.log", ""),
            bash_history: PathBuf::new(),
            database: scratch.path().join("why.db"),
            installer_status: scratch.path().join("initial-status.gz"),
        }
    }

    /// Writes the original-install file, packed as the installer packs it.
    fn original(scratch: &Scratch, status: &str) {
        let plain = scratch.write("initial-status", status);
        assert!(Command::new("gzip").arg(plain).status().unwrap().success());
    }

    /// The exit code or error, standard output and standard error.
    fn exported(
        paths: &Paths,
        computer: &Fake,
        output: Option<&Path>,
    ) -> (Result<u8, String>, String, String) {
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code =
            run(paths, output, computer, &mut out, &mut err).map_err(|failure| failure.to_string());
        let text = |bytes| String::from_utf8(bytes).unwrap();
        (code, text(out), text(err))
    }

    /// One row from apt's logs.
    fn logged(package: &str, when: &str, command: &str) -> Install {
        Install {
            package: package.to_string(),
            arch: Some("amd64".to_string()),
            version: None,
            time: None,
            local_time: Some(format!("2026-{when}:00")),
            utc_offset: None,
            command: Some(command.to_string()),
            folder: None,
            uid: None,
            automatic: Some(false),
            failed: Some(false),
            source: Source::AptLog,
        }
    }

    const NODE: &str = "https://deb.nodesource.com/node_22.x nodistro/main amd64 Packages";
    const ARCHIVE: &str = "http://archive.ubuntu.com/ubuntu noble/main amd64 Packages";
    const HASHICORP: &str = "https://apt.releases.hashicorp.com noble/main amd64 Packages";

    /// The computer of the example in the design.
    fn example(scratch: &Scratch) -> (Paths, Fake) {
        let paths = paths(scratch);
        original(
            scratch,
            "Package: bash\nStatus: install ok installed\nArchitecture: amd64\n\n\
             Package: tzdata\nArchitecture: all\n",
        );
        let mut libjq = logged("libjq1", "02-05 08:30", "apt install jq");
        libjq.automatic = Some(true);
        let mut node = logged("nodejs", "02-03 14:40", "apt install nodejs");
        node.folder = Some("/home/alex/shop".to_string());
        let mut foreign = logged("libexample1", "02-10 16:22", "apt install libexample1:i386");
        foreign.arch = Some("i386".to_string());
        let mut terraform = logged("terraform", "03-01 10:03", "apt install terraform");
        terraform.folder = Some("/home/alex/infra".to_string());
        let installs = [
            libjq,
            node,
            logged(
                "printer-driver-cups-pdf",
                "01-20 09:12",
                "apt install cups printer-driver-cups-pdf",
            ),
            logged(
                "linux-headers-6.8.0-49-generic",
                "02-07 11:05",
                "apt install linux-headers-6.8.0-49-generic",
            ),
            foreign,
            terraform,
        ];
        let mut store = Store::open(&paths.database).unwrap();
        store.save(&installs).unwrap();
        store
            .set_note("printer-driver-cups-pdf", "office printer")
            .unwrap();
        store.set_note("terraform", "work servers").unwrap();

        let repositories = [
            MAIN.to_string(),
            source(NODE, "o=. nodistro,a=nodistro,n=nodistro"),
            source(HASHICORP, "o=HashiCorp,a=noble,n=noble"),
        ]
        .concat();
        let packages = [
            block("libjq1", &[ARCHIVE], &[]),
            block("nodejs", &[NODE], &[ARCHIVE]),
            block("printer-driver-cups-pdf", &[ARCHIVE], &[]),
            block("linux-headers-6.8.0-49-generic", &[ARCHIVE], &[]),
            block("libexample1:i386", &[ARCHIVE], &[]),
            block("example-editor", &[], &[]),
            block("terraform", &[HASHICORP], &[]),
        ]
        .concat();
        let manual = [
            "bash",
            "example-editor",
            "libexample1:i386",
            "libjq1",
            "linux-headers-6.8.0-49-generic",
            "nodejs",
            "printer-driver-cups-pdf",
            "terraform",
            "tzdata",
        ];
        (paths, Fake::new(&manual, sources(&repositories), packages))
    }

    /// The example of `export` in the design.
    fn spec_example() -> &'static str {
        let (_, section) = SPEC.split_once("\n### export\n\n```\n").unwrap();
        let (example, _) = section.split_once("```\n").unwrap();
        example
    }

    #[test]
    fn matches_the_spec_example() {
        let scratch = Scratch::new();
        let (paths, computer) = example(&scratch);
        let (code, out, err) = exported(&paths, &computer, None);
        assert_eq!((code, err.as_str()), (Ok(0), ""));
        assert_eq!(out, spec_example());
    }

    #[test]
    fn is_stable_and_asks_once_for_all_chosen() {
        let scratch = Scratch::new();
        let (paths, computer) = example(&scratch);
        let first = exported(&paths, &computer, None);
        assert_eq!(first, exported(&paths, &computer, None));
        let asked = computer.asked.borrow();
        assert_eq!(asked.len(), 2);
        // The original ones are not asked about.
        assert_eq!(
            asked[0],
            [
                "example-editor",
                "libexample1:i386",
                "libjq1",
                "linux-headers-6.8.0-49-generic",
                "nodejs",
                "printer-driver-cups-pdf",
                "terraform",
            ]
        );
    }

    /// Decision 1.
    #[test]
    fn says_when_the_original_install_is_missing() {
        let scratch = Scratch::new();
        let (paths, computer) = example(&scratch);
        fs::remove_file(&paths.installer_status).unwrap();
        let (code, out, _) = exported(&paths, &computer, None);
        assert_eq!(code, Ok(0));
        assert!(
            out.starts_with(
                "# May include packages that came with the system: its list of original \
                 packages is missing.\n# Made by why-installed on Ubuntu 24.04."
            ),
            "{out}"
        );
        // All are included then, and one without a block is not found.
        assert!(out.contains("\n# bash (no repository known)\n"), "{out}");
        assert!(out.contains("\n# tzdata (no repository known)\n"), "{out}");
    }

    #[test]
    fn refuses_an_original_install_file_it_cannot_use() {
        for content in [&b""[..], b"not gzip"] {
            let scratch = Scratch::new();
            let (paths, computer) = example(&scratch);
            fs::write(&paths.installer_status, content).unwrap();
            let (code, out, _) = exported(&paths, &computer, None);
            let error = code.unwrap_err();
            assert!(error.contains("initial-status.gz"), "{error}");
            assert_eq!(out, "");
        }
        // There, and unpackable, but it lists no package.
        let scratch = Scratch::new();
        let (paths, computer) = example(&scratch);
        fs::remove_file(&paths.installer_status).unwrap();
        original(&scratch, "nothing of use\n");
        let (code, out, _) = exported(&paths, &computer, None);
        let error = code.unwrap_err();
        assert!(error.contains("lists no package"), "{error}");
        assert_eq!(out, "");
        // A folder in its place.
        fs::remove_file(&paths.installer_status).unwrap();
        fs::create_dir(&paths.installer_status).unwrap();
        assert!(exported(&paths, &computer, None).0.is_err());
    }

    #[test]
    fn subtracts_originals_by_architecture() {
        let status = "Package: bash\nArchitecture: amd64\n\nPackage: tzdata\nArchitecture: all\n\n\
                      Package: libc6\nArchitecture: i386\nDescription: x\n Package: no\n\n\
                      Package: odd\n";
        let found: Vec<String> = originals(status, "amd64").into_iter().collect();
        assert_eq!(found, ["bash", "libc6:i386", "odd", "tzdata"]);
    }

    /// One removed and not purged is still written down, and did not come
    /// with the system.
    #[test]
    fn subtracts_only_originals_that_were_installed() {
        let stanza = |name: &str, status: &str| format!("Package: {name}\nStatus: {status}\n\n");
        let status = [
            stanza("here", "install ok installed"),
            stanza("held", "hold ok installed"),
            stanza("waiting", "install ok triggers-pending"),
            stanza("awaiting", "install ok triggers-awaited"),
            stanza("removed", "deinstall ok config-files"),
            stanza("purged", "purge ok not-installed"),
            stanza("halfway", "install ok half-installed"),
        ]
        .concat();
        let found: Vec<String> = originals(&status, "amd64").into_iter().collect();
        assert_eq!(found, ["awaiting", "held", "here", "waiting"]);
    }

    /// Decision 2.
    #[test]
    fn writes_nothing_without_apts_lists() {
        let cases = [
            sources(""),
            // Only the updates, not the main suite.
            sources(&source(
                ARCHIVE,
                "v=24.04,o=Ubuntu,a=noble-updates,n=noble,l=Ubuntu",
            )),
        ];
        for listed in cases {
            let scratch = Scratch::new();
            let (paths, mut computer) = example(&scratch);
            computer.sources = listed;
            let target = scratch.write("list.txt", "the old list\n");
            let (code, out, _) = exported(&paths, &computer, Some(&target));
            let error = code.unwrap_err();
            assert!(error.contains("`sudo apt update`"), "{error}");
            assert_eq!(out, "");
            assert_eq!(fs::read_to_string(&target).unwrap(), "the old list\n");
        }
    }

    #[test]
    fn writes_nothing_without_a_code_name() {
        for os_release in ["", "NAME=Ubuntu\nVERSION_ID=24.04\nUBUNTU_CODENAME=\n"] {
            let scratch = Scratch::new();
            let (paths, mut computer) = example(&scratch);
            computer.os_release = os_release.to_string();
            let (code, out, _) = exported(&paths, &computer, None);
            let error = code.unwrap_err();
            assert!(error.contains("UBUNTU_CODENAME"), "{error}");
            assert_eq!(out, "");
        }
    }

    #[test]
    fn reads_os_release() {
        let some = |text: &str| Some(text.to_string());
        assert_eq!(
            system_of(OS),
            System {
                name: some("Ubuntu"),
                release: some("24.04"),
                codename: some("noble"),
            }
        );
        assert_eq!(
            system_of("# NAME=no\nNAME='Linux \"Mint\"'\nVERSION_ID=\"a \\\"b\\\" \\$c\"\n"),
            System {
                name: some("Linux \"Mint\""),
                release: some("a \"b\" $c"),
                codename: None,
            }
        );
        assert_eq!(
            system_of("NAME=\"\"\nVERSION_ID=\nPRETTY_NAME=x\nnonsense\n"),
            System::default()
        );
    }

    #[test]
    fn writes_unknown_for_what_os_release_does_not_say() {
        let text = render(&System::default(), &[], None);
        assert_eq!(
            text,
            "# Made by why-installed on unknown unknown. Use it on the same release:\n\
             # If a name is not found, apt installs nothing. A renamed package is installed \
             under its new name.\n\
             # Install: sudo apt update && sudo apt install $(grep -v '^#' THIS_FILE)\n"
        );
    }

    /// A list that was not looked for is not said to be missing.
    #[test]
    fn says_why_the_original_list_was_not_used() {
        for (unlisted, why) in [
            (Unlisted::Missing, "is missing"),
            (Unlisted::Hidden, "could not be looked for"),
        ] {
            let list = render(&System::default(), &[], Some(unlisted));
            let first = format!(
                "# May include packages that came with the system: its list of original \
                 packages {why}.\n# Made by why-installed "
            );
            assert!(list.starts_with(&first), "{list}");
        }
    }

    /// The owner's rule: nobody is shown a command that says yes for them.
    #[test]
    fn shows_no_command_that_says_yes_beforehand() {
        let command = "sudo apt update && sudo apt install $(grep -v '^#' ";
        let readme = include_str!("../../README.md");
        let list = render(&System::default(), &[], None);
        for text in [SPEC, readme, &list] {
            assert!(text.contains(command), "{text}");
            for line in text.lines().filter(|line| line.contains("$(grep")) {
                assert!(!line.contains(" -y"), "{line}");
                // `apt-get` reads `NAME:native` that it does not find as a pattern.
                assert!(!line.contains("apt-get"), "{line}");
            }
        }
    }

    /// Decisions 2 and 3: which repositories count.
    #[test]
    fn counts_only_this_release_of_ubuntu() {
        let cases = [
            (
                "v=24.04,o=Ubuntu,a=noble,n=noble,l=Ubuntu,c=main,b=amd64",
                true,
                true,
            ),
            (
                "v=24.04,o=Ubuntu,a=noble-security,n=noble,l=Ubuntu",
                true,
                false,
            ),
            ("v=24.04,o=Ubuntu,a=noble-backports,n=noble", true, false),
            ("v=24.04,o=Ubuntu,n=noble", true, false),
            ("v=24.04,o=Ubuntu,a=noble-proposed,n=noble", false, false),
            // The debug symbols have no `v=`.
            ("o=Ubuntu,a=noble,n=noble,l=Ubuntu,c=main", false, false),
            ("v=,o=Ubuntu,a=noble,n=noble", false, false),
            ("v=20.04,o=Ubuntu,a=focal,n=focal", false, false),
            ("v=24.04,o=Ubuntu,a=noble", false, false),
            ("v=24.04,a=noble,n=noble,l=Ubuntu", false, false),
            ("v=24.04,o=UbuntuESM,a=noble,n=noble", false, false),
            (
                "v=24.04,o=LP-PPA-example,a=noble,n=noble,l=Ubuntu",
                false,
                false,
            ),
            ("v=24.04,o=NotUbuntu,a=noble,n=noble", false, false),
            ("v=24.04,o=,a=noble,n=noble", false, false),
            ("v=24.04,o=Ubuntu,a=noble,n=noble2", false, false),
            ("c=", false, false),
            ("", false, false),
        ];
        for (release, counts, main) in cases {
            let listed = sources(&source(ARCHIVE, release));
            let found = repositories(&listed, "noble");
            let found = found.get(ARCHIVE).unwrap();
            assert_eq!((found.counts, found.main), (counts, main), "{release}");
        }
    }

    #[test]
    fn reads_any_priority_and_stops_at_the_pins() {
        let listed = "Package files:\n 100 /var/lib/dpkg/status\n     release a=now\n -10 \
                      http://a.example ./ Packages\n     release o=Ubuntu,v=1,n=noble\n     \
                      origin a.example\n1001 http://b.example noble/main amd64 Packages\n     \
                      release v=24.04,o=Ubuntu,a=noble,n=noble\n100000 file:/c ./ Packages\n\
                      Pinned packages:\n     hello -> 2.10 with priority 1001\n     500 \
                      -> x with priority -1\n";
        let found = repositories(listed, "noble");
        let described: Vec<&str> = found.keys().map(String::as_str).collect();
        assert_eq!(
            described,
            [
                "/var/lib/dpkg/status",
                "file:/c ./ Packages",
                "http://a.example ./ Packages",
                "http://b.example noble/main amd64 Packages",
            ]
        );
        assert!(found["http://a.example ./ Packages"].counts);
        assert!(found["http://b.example noble/main amd64 Packages"].main);
        assert!(!found["file:/c ./ Packages"].counts);
    }

    #[test]
    fn takes_address_and_suite() {
        for (described, address, suite) in [
            (ARCHIVE, "http://archive.ubuntu.com/ubuntu", "noble"),
            (NODE, "https://deb.nodesource.com/node_22.x", "nodistro"),
            ("file:/r/bare ./ Packages", "file:/r/bare", "./"),
            (
                "http://a.example stable/ Packages",
                "http://a.example",
                "stable/",
            ),
            (
                "http://a.example bookworm/updates/main amd64 Packages",
                "http://a.example",
                "bookworm/updates",
            ),
            (
                "cdrom://[Ubuntu 24.04] noble/main amd64 Packages",
                "cdrom://[Ubuntu 24.04]",
                "noble",
            ),
        ] {
            let found = place(described);
            assert_eq!(
                (found.address.as_str(), found.suite.as_str()),
                (address, suite),
                "{described}"
            );
        }
    }

    /// Decisions 3, 5 and 7: where a package can come from.
    #[test]
    fn finds_origins() {
        let pro = "https://esm.ubuntu.com/apps/ubuntu noble-apps-security/main amd64 Packages";
        let old = "http://archive.ubuntu.com/ubuntu focal/main amd64 Packages";
        let listed = sources(
            &[
                MAIN.to_string(),
                source(NODE, "o=Node,a=nodistro,n=nodistro"),
                source(HASHICORP, "o=HashiCorp,a=noble,n=noble"),
                source(pro, "v=24.04,o=UbuntuESMApps,a=noble-apps-security,n=noble"),
                source(old, "v=20.04,o=Ubuntu,a=focal,n=focal"),
            ]
            .concat(),
        );
        let repositories = repositories(&listed, "noble");
        // Lines of a pinned package, and of phased updates.
        let pinned = "pinned:\n  Installed: 2\n  Candidate: 1\n  Package pin: 1\n  Version \
                      table:\n *** 2 -10\n       1001 https://apt.releases.hashicorp.com \
                      noble/main amd64 Packages\n        100 /var/lib/dpkg/status\n     1 1001 \
                      (phased 10%)\n";
        let packages = [
            block("ubuntu", &[ARCHIVE], &[]),
            block("both", &[NODE], &[ARCHIVE]),
            block("newer-in-ubuntu", &[], &[ARCHIVE]),
            block("only-there", &[HASHICORP], &[]),
            block("gone", &[], &[HASHICORP]),
            block("local", &[], &[]),
            block("from-pro", &[pro], &[ARCHIVE]),
            block("from-old", &[old], &[]),
            block("unlisted", &["http://x.example ./ Packages"], &[]),
            block("foreign:i386", &[ARCHIVE], &[]),
            pinned.to_string(),
        ]
        .concat();
        let found = origins(&packages, &repositories);
        let at = |described: &str| Some(place(described));
        let origin = |ubuntu, place, elsewhere| Origin {
            ubuntu,
            place,
            elsewhere,
        };
        let expected = [
            ("ubuntu", origin(true, at(ARCHIVE), None)),
            ("both", origin(true, at(NODE), at(NODE))),
            // The installed version is in no repository, so nothing is said.
            ("newer-in-ubuntu", origin(true, at(ARCHIVE), None)),
            ("only-there", origin(false, at(HASHICORP), at(HASHICORP))),
            ("gone", origin(false, at(HASHICORP), None)),
            ("local", origin(false, None, None)),
            ("from-pro", origin(true, at(pro), None)),
            ("from-old", origin(false, at(old), at(old))),
            (
                "unlisted",
                origin(
                    false,
                    at("http://x.example ./ Packages"),
                    at("http://x.example ./ Packages"),
                ),
            ),
            ("foreign:i386", origin(true, at(ARCHIVE), None)),
            ("pinned", origin(false, at(HASHICORP), at(HASHICORP))),
        ];
        assert_eq!(found.len(), expected.len());
        for (name, origin) in expected {
            assert_eq!(found.get(name), Some(&origin), "{name}");
        }
    }

    fn item(name: &str, ubuntu: bool) -> Item {
        Item {
            name: name.to_string(),
            origin: Origin {
                ubuntu,
                place: None,
                elsewhere: None,
            },
            latest: None,
            note: None,
        }
    }

    /// The lines after `grep -v '^#'`, without the empty ones, which `$( )`
    /// drops.
    fn uncommented(list: &str) -> Vec<String> {
        let mut grep = Command::new("grep")
            .args(["-v", "^#"])
            .env("LC_ALL", "C")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        grep.stdin
            .take()
            .unwrap()
            .write_all(list.as_bytes())
            .unwrap();
        let output = grep.wait_with_output().unwrap();
        String::from_utf8(output.stdout)
            .unwrap()
            .split('\n')
            .filter(|line| !line.is_empty())
            .map(str::to_string)
            .collect()
    }

    /// Decisions 4 and 5: the parts.
    #[test]
    fn puts_each_package_in_one_part() {
        let tied = [
            "grub2",
            "grub-pc",
            "grub-pc-bin",
            "grub-efi-amd64-signed",
            "grub-gfxpayload-lists",
            "shim",
            "shim-signed",
            "systemd-boot",
            "systemd-boot-efi",
            "refind",
            "linux-generic",
            "linux-aws",
            "linux-image-6.8.0-49-generic",
            "linux-libc-dev-extra",
            "linux-generic:i386",
            // Boot loaders too: installing one removes `grub-pc`.
            "grub-coreboot",
            "grub-ieee1275",
            "grub-linuxbios",
            "grub-xen",
            "boot-managed-by-snapd",
            // Every name that starts so.
            "grub",
            "grub-common",
            "grub2-common",
            "ubiquity",
            "ubiquity-frontend-gtk",
            "oem-config",
            "oem-config-gtk",
            "boot-managed-by-snapd:i386",
            // A boot manager that declares no conflict: on a machine with an
            // EFI folder its install fails and leaves a protected package.
            "nullboot",
            // The other names that are on the list one by one.
            "efibootguard",
            "extlinux",
            "dell-recovery-bootloader",
            "ostree-boot",
            "palo",
            "flash-kernel",
            "u-boot-menu",
        ];
        let active = [
            "shim-helper",
            // Tools and harmless files.
            "efibootmgr",
            "syslinux",
            "syslinux-efi",
            "isolinux",
            "pxelinux",
            "u-boot-tools",
            "u-boot-qemu",
            "ovmf",
            "qemu-efi-aarch64",
            "secureboot-db",
            "shimmer-themes",
            "refind-theme",
            "os-prober",
            "memtest86+",
            "linux-firmware",
            "linux-libc-dev",
            "linuxinfo",
            "util-linux",
        ];
        for name in tied {
            for ubuntu in [true, false] {
                let list = render(&System::default(), &[item(name, ubuntu)], None);
                let address = if ubuntu { "" } else { " (no repository known)" };
                let add = if name.ends_with(":i386") {
                    "# Some are for another architecture. Before installing those, also \
                     run:\n#   sudo dpkg --add-architecture i386\n#   sudo apt update\n"
                } else {
                    ""
                };
                let part = format!(
                    "\n# May not suit another computer: boot, kernel and installer packages.\n\
                     {add}# {name}{address}\n#   No install recorded.\n"
                );
                assert!(list.ends_with(&part), "{list}");
            }
        }
        for name in active {
            let list = render(&System::default(), &[item(name, true)], None);
            let written = name.replace("86+", "86+:native");
            assert!(
                list.ends_with(&format!("\n\n# No install recorded.\n{written}\n")),
                "{list}"
            );
        }
        // Not in Ubuntu wins over another architecture.
        let items = [
            item("a:i386", true),
            item("b:armhf", true),
            item("c:i386", false),
        ];
        let list = render(&System::default(), &items, None);
        let parts = "\n\n# For another architecture. First run these, then install them by \
                     name:\n#   sudo dpkg --add-architecture armhf\n#   sudo dpkg \
                     --add-architecture i386\n#   sudo apt update\n# a:i386\n#   No install \
                     recorded.\n# b:armhf\n#   No install recorded.\n\n# Not found in this \
                     computer's lists of Ubuntu packages. Add the source first, if one is \
                     shown.\n# Some are for another architecture. Before installing those, also \
                     run:\n#   sudo dpkg --add-architecture i386\n#   sudo apt update\n# \
                     c:i386 (no repository known)\n#   No install recorded.\n";
        assert!(list.ends_with(parts), "{list}");
        assert_eq!(uncommented(&list), Vec::<String>::new());
    }

    /// apt finds no package of another architecture until it is added, in
    /// whichever part it stands.
    #[test]
    fn names_the_architectures_of_each_commented_part() {
        let items = [
            item("grub-a:i386", true),
            item("grub-b:armhf", false),
            item("grub-c:i386", false),
            item("d:riscv64", false),
            item("e", false),
        ];
        let list = render(&System::default(), &items, None);
        let some = "# Some are for another architecture. Before installing those, also run:\n";
        let update = "#   sudo apt update\n";
        let tied = format!(
            "\n# May not suit another computer: boot, kernel and installer packages.\n{some}#   \
             sudo dpkg --add-architecture armhf\n#   sudo dpkg --add-architecture \
             i386\n{update}# grub-a:i386\n"
        );
        assert!(list.contains(&tied), "{list}");
        let elsewhere = format!(
            "Add the source first, if one is shown.\n{some}#   sudo dpkg --add-architecture \
             riscv64\n{update}# d:riscv64 (no repository known)\n"
        );
        assert!(list.contains(&elsewhere), "{list}");
        assert_eq!(uncommented(&list), Vec::<String>::new());
    }

    /// A commented package that Ubuntu has, but that is installed from
    /// elsewhere, says so too.
    #[test]
    fn says_where_a_commented_package_came_from() {
        let mut items = [
            item("grub-pc", true),
            item("a:i386", true),
            item("b", false),
        ];
        for item in &mut items {
            item.origin.elsewhere = Some(Place {
                address: "https://example.com/apt".to_string(),
                suite: "noble".to_string(),
            });
        }
        items[0].note = Some("mine".to_string());
        let list = render(&System::default(), &items, None);
        let from = "#   Installed here from https://example.com/apt noble. Without that source, \
                    this installs Ubuntu's version.\n";
        let tied = format!("# grub-pc\n#   No install recorded.\n#   Note: mine\n{from}");
        assert!(list.contains(&tied), "{list}");
        let foreign = format!("# a:i386\n#   No install recorded.\n{from}");
        assert!(list.contains(&foreign), "{list}");
        // Ubuntu has no version of `b` to install instead.
        assert_eq!(list.matches("Installed here from").count(), 2, "{list}");
    }

    /// apt reads `NAME+` as a request to install `NAME`, and `NAME-` as one to
    /// remove it, if it finds no package of the whole name.
    #[test]
    fn writes_native_after_a_name_that_apt_would_read_as_a_request() {
        let items = [
            item("a.b", true),
            item("c+d-e", true),
            item("g++", true),
            item("x-", true),
            // Commented out, and not to be installed as they are written.
            item("grub+", true),
            item("y+", false),
            // It ends in its architecture.
            item("z+:i386", true),
        ];
        let list = render(&System::default(), &items, None);
        assert_eq!(
            uncommented(&list),
            ["a.b", "c+d-e", "g++:native", "x-:native"]
        );
        for commented in [
            "\n# grub+\n",
            "\n# y+ (no repository known)\n",
            "\n# z+:i386\n",
        ] {
            assert!(list.contains(commented), "{list}");
        }
    }

    #[test]
    fn shows_an_error_and_unknown_facts() {
        let mut row = logged("a", "01-02 03:04", "x");
        row.command = None;
        row.failed = Some(true);
        row.automatic = None;
        let mut came = row.clone();
        came.automatic = Some(true);
        let latest = |install| {
            Some(Dated {
                install,
                shown: None,
            })
        };
        let mut items = [item("a", true), item("b", false)];
        items[0].latest = latest(row);
        items[1].latest = latest(came);
        let list = render(&System::default(), &items, None);
        assert!(
            list.contains("\n# unknown | unknown | folder unknown | error\na\n"),
            "{list}"
        );
        let came = "\n#   unknown | came along with: unknown | folder unknown | error\n";
        assert!(list.contains(came), "{list}");
    }

    /// Decision 9: the rows that count, for the architecture of the name.
    #[test]
    fn shows_the_latest_install_of_the_architecture() {
        let scratch = Scratch::new();
        let paths = paths(&scratch);
        let mut store = Store::open(&paths.database).unwrap();
        let native = logged("lib", "01-01 00:00", "apt install lib");
        let mut foreign = logged("lib", "03-01 00:00", "apt install lib:i386");
        foreign.arch = Some("i386".to_string());
        let earlier = logged("lib", "02-01 00:00", "apt install lib again");
        store.save(&[native, foreign, earlier]).unwrap();
        let computer = Fake::new(
            &["lib", "lib:i386"],
            sources(MAIN),
            [
                block("lib", &[ARCHIVE], &[]),
                block("lib:i386", &[ARCHIVE], &[]),
            ]
            .concat(),
        );
        let (code, out, _) = exported(&paths, &computer, None);
        assert_eq!(code, Ok(0));
        let native = "\n# 2026-02-01 00:00 | apt install lib again | folder unknown\nlib\n";
        assert!(out.contains(native), "{out}");
        let foreign =
            "\n# lib:i386\n#   2026-03-01 00:00 | apt install lib:i386 | folder unknown\n";
        assert!(out.contains(foreign), "{out}");
    }

    /// A seeded random test: whatever the texts hold, only the active names
    /// are left uncommented.
    #[test]
    fn a_note_cannot_add_a_package() {
        const PIECES: &[&str] = &[
            "\n",
            "\r",
            "\r\n",
            "\u{b}",
            "\u{c}",
            "\u{85}",
            "\u{2028}",
            "\u{2029}",
            "\0",
            "\u{1b}[2J",
            "\u{202e}",
            "\t",
            " ",
            "#",
            "evil-package",
            "$(evil)",
            "`x`",
            "\\",
            "\u{e9}",
            "-y",
        ];
        let mut random = Random(0x9e37_79b9_7f4a_7c15);
        let names = [
            "active",
            "foreign:i386",
            "linux-generic",
            "missing",
            "other-active",
            "plus+",
            "with-dash-",
        ];
        for round in 0..200_usize {
            let mut text = || {
                let mut text = String::new();
                for _ in 0..random.below(8) {
                    text += PIECES[random.below(PIECES.len())];
                }
                text
            };
            let items: Vec<Item> = names
                .iter()
                .map(|&name| {
                    let mut install = logged(name, "01-01 00:00", &text());
                    install.folder = Some(text());
                    let from = Place {
                        address: text(),
                        suite: text(),
                    };
                    Item {
                        name: name.to_string(),
                        origin: Origin {
                            ubuntu: name != "missing",
                            place: Some(from.clone()),
                            elsewhere: Some(from),
                        },
                        latest: Some(Dated {
                            install,
                            shown: Some(text()),
                        }),
                        note: Some(text()),
                    }
                })
                .collect();
            let system = System {
                name: Some(text()),
                release: Some(text()),
                codename: None,
            };
            let unlisted = [None, Some(Unlisted::Missing), Some(Unlisted::Hidden)];
            let list = render(&system, &items, unlisted[round % 3]);
            assert_eq!(
                uncommented(&list),
                [
                    "active",
                    "other-active",
                    "plus+:native",
                    "with-dash-:native"
                ],
                "{round}: {list:?}"
            );
            assert!(
                !list.chars().any(|c| c.is_control() && c != '\n'),
                "{round}: {list:?}"
            );
        }
    }

    /// A repository with a random release line, and what the design says of it.
    struct Made {
        described: String,
        release: String,
        address: String,
        suite: &'static str,
        counts: bool,
        main: bool,
        pro: bool,
    }

    fn made(random: &mut Random, number: usize) -> Made {
        let mut one_of = |values: &[Option<&'static str>]| {
            values.get(random.below(values.len())).copied().flatten()
        };
        let origin = one_of(&[
            Some("Ubuntu"),
            Some("Ubuntu"),
            Some("Ubuntu"),
            None,
            Some(""),
            Some("ubuntu"),
            Some("Ubuntu2"),
            Some("UbuntuESM"),
            Some("UbuntuESMApps"),
            Some("LP-PPA-example"),
        ]);
        let version = one_of(&[Some("24.04"), Some("24.04"), None, Some("")]);
        let codename = one_of(&[Some("noble"), Some("noble"), Some("focal"), None, Some("")]);
        let archive = one_of(&[
            Some("noble"),
            Some("noble-updates"),
            Some("noble-proposed"),
            Some("stable"),
            None,
        ]);
        let suite = one_of(&[
            Some("noble"),
            Some("noble-updates"),
            Some("focal"),
            Some("./"),
        ])
        .unwrap_or("./");
        let address = format!("http://h{number}.example/ubuntu");
        let described = if suite == "./" {
            format!("{address} ./ Packages")
        } else {
            format!("{address} {suite}/universe amd64 Packages")
        };
        let release: Vec<String> = [
            ("v", version),
            ("o", origin),
            ("a", archive),
            ("n", codename),
        ]
        .into_iter()
        .filter_map(|(name, value)| value.map(|value| format!("{name}={value}")))
        .collect();
        let counts = origin == Some("Ubuntu")
            && version == Some("24.04")
            && codename == Some("noble")
            && archive != Some("noble-proposed");
        Made {
            described,
            release: release.join(","),
            address,
            suite,
            counts,
            main: counts && archive == Some("noble"),
            pro: origin.is_some_and(|origin| origin.starts_with("UbuntuESM")),
        }
    }

    /// A priority as apt writes it, of any width.
    fn priority(random: &mut Random) -> String {
        let priorities = [500, 100, 1, 0, -1, -10, 990, 1001, 32767, -32768];
        let priority = priorities.get(random.below(priorities.len())).unwrap();
        format!("{priority:>4}")
    }

    /// Some of the repositories, in any order.
    fn some_of<'a>(random: &mut Random, made: &'a [Made]) -> Vec<&'a Made> {
        (0..random.below(3))
            .filter_map(|_| made.get(random.below(made.len())))
            .collect()
    }

    /// A seeded random test: repositories with any release lines, and versions
    /// from any of them, against the rules of the design.
    #[test]
    fn takes_origins_from_random_policy_texts() {
        let mut random = Random(0x2545_f491_4f6c_dd1d);
        for round in 0..3000_u32 {
            let count = random.below(5);
            let repos: Vec<Made> = (0..count).map(|number| made(&mut random, number)).collect();
            let mut listed = String::new();
            for repo in &repos {
                for piece in [
                    &priority(&mut random),
                    " ",
                    &repo.described,
                    "\n     release ",
                    &repo.release,
                    "\n     origin h\n",
                ] {
                    listed.push_str(piece);
                }
            }
            let said = repositories(&sources(&listed), "noble");
            assert_eq!(
                said.values().any(|repository| repository.main),
                repos.iter().any(|repo| repo.main),
                "{round}: {listed}"
            );

            let installed = some_of(&mut random, &repos);
            let other = some_of(&mut random, &repos);
            let newer = !other.is_empty() && random.below(2) == 0;
            let version = |random: &mut Random, mark: &str, from: &[&Made]| {
                let head = [mark, "1.0 ", priority(random).trim_start(), "\n"].concat();
                let sources = from.iter().map(|repo| {
                    ["       ", &priority(random), " ", &repo.described, "\n"].concat()
                });
                [head].into_iter().chain(sources).collect::<String>()
            };
            let mut text =
                "jq:\n  Installed: 1.0\n  Candidate: (none)\n  Version table:\n".to_string();
            if newer {
                text += &version(&mut random, "     ", &other);
            }
            text += &version(&mut random, " *** ", &installed);
            text += "        100 /var/lib/dpkg/status\n";
            if !newer && !other.is_empty() {
                text += &version(&mut random, "     ", &other);
            }

            let all: Vec<&Made> = if newer {
                other.iter().chain(&installed).copied().collect()
            } else {
                installed.iter().chain(&other).copied().collect()
            };
            let shown = |repo: &&Made| Place {
                address: repo.address.clone(),
                suite: repo.suite.to_string(),
            };
            let expected = Origin {
                ubuntu: all.iter().any(|repo| repo.counts),
                place: installed.first().or(all.first()).map(shown),
                elsewhere: installed
                    .first()
                    .filter(|_| !installed.iter().any(|repo| repo.counts || repo.pro))
                    .map(shown),
            };
            assert_eq!(
                origins(&text, &said).get("jq"),
                Some(&expected),
                "{round}: {listed}{text}"
            );
        }
    }

    #[test]
    fn writes_only_the_top_lines_without_a_chosen_package() {
        let scratch = Scratch::new();
        let (paths, mut computer) = example(&scratch);
        computer.manual = ["bash"].map(str::to_string).into();
        let (code, out, _) = exported(&paths, &computer, None);
        assert_eq!(code, Ok(0));
        assert_eq!(out.lines().count(), 3, "{out}");
        // `apt-cache policy` without names would answer something else.
        assert!(computer.asked.borrow().is_empty());
    }

    #[test]
    fn lists_every_chosen_package_once() {
        let scratch = Scratch::new();
        let (paths, mut computer) = example(&scratch);
        computer.packages = String::new();
        let (code, out, _) = exported(&paths, &computer, None);
        assert_eq!(code, Ok(0));
        for name in &computer.manual {
            let times = out
                .lines()
                .filter(|line| line.split(' ').nth(1) == Some(name))
                .count();
            let original = name == "bash" || name == "tzdata";
            assert_eq!(times, usize::from(!original), "{name}: {out}");
        }
    }

    /// Decision 13: warnings go to standard error, never into the list.
    #[test]
    fn refreshes_first_and_keeps_warnings_out_of_the_list() {
        let scratch = Scratch::new();
        let (paths, computer) = example(&scratch);
        fs::remove_file(&paths.hook_log).unwrap();
        scratch.write(
            "apt/history.log",
            "Start-Date: 2026-04-01  10:00:00\nCommandline: apt install example-editor\n\
             Install: example-editor:amd64 (1)\nEnd-Date: 2026-04-01  10:00:01\n\n\
             nonsense\n\n",
        );
        let (code, out, err) = exported(&paths, &computer, None);
        assert_eq!(code, Ok(0));
        assert!(
            out.contains("\n#   2026-04-01 10:00 | apt install example-editor | folder unknown\n"),
            "{out}"
        );
        assert!(err.contains("the hook is not installed"), "{err}");
        assert!(!out.contains("warning"), "{out}");
    }

    /// As `why`: a damaged entry may be the one that is missing.
    #[test]
    fn says_how_many_entries_were_damaged() {
        let scratch = Scratch::new();
        let (paths, computer) = example(&scratch);
        scratch.write("apt/history.log", "Start-Date: nonsense\n\n");
        let (_, out, err) = exported(&paths, &computer, None);
        assert!(out.contains("No install recorded."), "{out}");
        assert_eq!(err, "Skipped 1 damaged entry.\n");
    }

    /// Closed output is an [`io::Error`], which `main` answers with exit 0.
    #[test]
    fn survives_a_closed_pipe() {
        struct Closed;
        impl Write for Closed {
            fn write(&mut self, _: &[u8]) -> io::Result<usize> {
                Err(ErrorKind::BrokenPipe.into())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let scratch = Scratch::new();
        let (paths, computer) = example(&scratch);
        let mut err = Vec::new();
        let failure = run(&paths, None, &computer, &mut Closed, &mut err).unwrap_err();
        let kind = failure.downcast_ref::<io::Error>().map(io::Error::kind);
        assert_eq!(kind, Some(ErrorKind::BrokenPipe));
        assert_eq!(err, b"");
    }

    fn mode(path: &Path) -> u32 {
        fs::metadata(path).unwrap().mode() & 0o7777
    }

    fn names(folder: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(folder)
            .unwrap()
            .map(|file| file.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    /// A warning that cannot be written never stops the list: exit 0 of
    /// `--output` means that the file is there.
    #[test]
    fn writes_the_list_though_no_warning_can_be_written() {
        struct Broken(ErrorKind);
        impl Write for Broken {
            fn write(&mut self, _: &[u8]) -> io::Result<usize> {
                Err(self.0.into())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        for kind in [ErrorKind::BrokenPipe, ErrorKind::StorageFull] {
            let scratch = Scratch::new();
            let (paths, computer) = example(&scratch);
            // One warning, and the count of damaged entries.
            fs::remove_file(&paths.hook_log).unwrap();
            scratch.write("apt/history.log", "Start-Date: nonsense\n\n");
            let target = scratch.path().join("list");
            let mut out = Vec::new();
            let code = run(
                &paths,
                Some(&target),
                &computer,
                &mut out,
                &mut Broken(kind),
            );
            assert_eq!(code.map_err(|failure| failure.to_string()), Ok(0));
            assert!(
                fs::read_to_string(&target)
                    .unwrap()
                    .starts_with("# Made by")
            );
            let code = run(&paths, None, &computer, &mut out, &mut Broken(kind));
            assert_eq!(code.map_err(|failure| failure.to_string()), Ok(0));
            assert_eq!(out, fs::read(&target).unwrap());
        }
    }

    #[test]
    fn says_that_an_empty_name_is_empty() {
        let error = save(Path::new(""), "new\n").unwrap_err().to_string();
        assert!(error.contains("the name of the file is empty"), "{error}");
    }

    /// Only a user who is not root can be refused a group, so the install test
    /// has the whole case.
    #[test]
    fn says_why_a_group_cannot_be_kept() {
        let refused = group_refused(ErrorKind::PermissionDenied.into());
        assert_eq!(refused.kind(), ErrorKind::PermissionDenied);
        assert_eq!(
            refused.to_string(),
            "the file belongs to a group this account may not give a file to, so it was not \
             replaced"
        );
        // Another failure keeps its own words.
        let other = group_refused(ErrorKind::StorageFull.into());
        assert_eq!(
            other.to_string(),
            io::Error::from(ErrorKind::StorageFull).to_string()
        );
    }

    /// Decision 11.
    #[test]
    fn writes_the_list_to_a_file() {
        let scratch = Scratch::new();
        let (paths, computer) = example(&scratch);
        let target = scratch.path().join("list.txt");
        let (code, out, err) = exported(&paths, &computer, Some(&target));
        assert_eq!((code, out.as_str(), err.as_str()), (Ok(0), "", ""));
        assert_eq!(fs::read_to_string(&target).unwrap(), spec_example());
        assert_eq!(mode(&target), 0o600);
    }

    #[test]
    fn keeps_the_permissions_and_the_link() {
        let scratch = Scratch::new();
        let folder = scratch.path();
        let real = scratch.write("real/list", "old");
        fs::set_permissions(&real, fs::Permissions::from_mode(0o644)).unwrap();
        // A relative link to a link.
        symlink("real/list", folder.join("first")).unwrap();
        symlink(folder.join("first"), folder.join("second")).unwrap();
        save(&folder.join("second"), "new\n").unwrap();
        assert_eq!(fs::read_to_string(&real).unwrap(), "new\n");
        assert_eq!(mode(&real), 0o644);
        assert!(folder.join("second").is_symlink());
        assert!(folder.join("first").is_symlink());
        assert_eq!(names(folder), ["first", "real", "second"]);
        assert_eq!(names(&folder.join("real")), ["list"]);

        // A link to a file that is not there yet.
        symlink("real/later", folder.join("dangling")).unwrap();
        save(&folder.join("dangling"), "new\n").unwrap();
        assert!(folder.join("dangling").is_symlink());
        assert_eq!(
            fs::read_to_string(folder.join("real/later")).unwrap(),
            "new\n"
        );
        assert_eq!(mode(&folder.join("real/later")), 0o600);
    }

    #[test]
    fn refuses_what_it_should_not_replace() {
        let scratch = Scratch::new();
        let folder = scratch.path();
        fs::create_dir(folder.join("sub")).unwrap();
        assert!(
            Command::new("mkfifo")
                .arg(folder.join("pipe"))
                .status()
                .unwrap()
                .success()
        );
        symlink("/dev/null", folder.join("device")).unwrap();
        symlink("loop", folder.join("loop")).unwrap();
        let before = names(folder);
        for target in [
            "sub",
            "pipe",
            "device",
            "loop",
            "missing/list",
            "pipe/list",
            "absent/",
        ] {
            let target = folder.join(target);
            let error = save(&target, "new\n").unwrap_err().to_string();
            assert!(error.contains(target.to_str().unwrap()), "{error}");
        }
        assert!(save(Path::new(""), "new\n").is_err());
        assert!(save(Path::new("/dev/full"), "new\n").is_err());
        assert_eq!(names(folder), before);
        assert_eq!(names(&folder.join("sub")), Vec::<String>::new());
    }

    /// A running program's file may not be written to, even by root, which the
    /// tests can be.
    #[test]
    fn refuses_a_file_it_may_not_write_to() {
        let scratch = Scratch::new();
        let program = scratch.path().join("sleep");
        // By another process: a copy made here would leave this one a handle to
        // write with, which a program that another test starts can hold for a
        // moment, and then the copy cannot be run.
        let copied = Command::new("cp").arg("/bin/sleep").arg(&program).status();
        assert!(copied.unwrap().success());
        let before = fs::read(&program).unwrap();
        let mut running = Command::new(&program).arg("30").spawn().unwrap();
        let saved = save(&program, "new\n");
        running.kill().unwrap();
        running.wait().unwrap();
        assert!(saved.is_err());
        assert_eq!(fs::read(&program).unwrap(), before);
        assert_eq!(names(scratch.path()), ["sleep"]);
    }

    #[test]
    fn leaves_nothing_behind_when_writing_fails() {
        let scratch = Scratch::new();
        let target = scratch.write("list", "old");
        let failed = replace(&target, |file| {
            file.write_all(b"half a li")?;
            Err(ErrorKind::StorageFull.into())
        });
        assert_eq!(failed.unwrap_err().kind(), ErrorKind::StorageFull);
        assert_eq!(fs::read_to_string(&target).unwrap(), "old");
        assert_eq!(names(scratch.path()), ["list"]);
    }

    /// A killed run can leave its temporary file, which the next one passes by.
    #[test]
    fn passes_by_a_file_that_a_killed_run_left() {
        let scratch = Scratch::new();
        let left = format!(".why-installed-{}-0.tmp", std::process::id());
        scratch.write(&left, "left");
        save(&scratch.path().join("list"), "new\n").unwrap();
        assert_eq!(names(scratch.path()), [left.as_str(), "list"]);
        assert_eq!(
            fs::read_to_string(scratch.path().join(&left)).unwrap(),
            "left"
        );
    }

    /// A file system without permissions refuses a change of them, so one is
    /// made only if it is needed.
    #[test]
    fn changes_a_mode_only_if_it_has_to() {
        for (existing, made, set) in [
            (None, 0o600, None),
            (None, 0o644, None),
            (None, 0o400, Some(0o600)),
            (None, 0o000, Some(0o600)),
            (Some(0o100_644), 0o600, Some(0o644)),
            (Some(0o100_600), 0o600, None),
            (Some(0o100_755), 0o755, None),
        ] {
            assert_eq!(mode_to_set(existing, made), set, "{existing:?} {made:o}");
        }
    }
}
