use std::collections::BTreeMap;
use std::fmt::{Debug, Display};
use std::io::{Cursor, Read};
use std::ops::Deref;
use std::rc::Rc;

use bon::Builder;
use cpclib_common::camino::{Utf8Path, Utf8PathBuf};
use cpclib_common::itertools::Itertools;
use cpclib_common::network;
use directories::ProjectDirs;
use flate2::read::GzDecoder;
use scraper::{Html, Selector};
use tar::Archive;
use liblzma::read::XzDecoder;

use crate::event::EventObserver;
use crate::runner::exec::{ExternRunner, RunInDir, Runner, TaskStdin, TaskStdout};

static GITHUB_URL: &str = "https://github.com";

/// From the release pages of the project, get the url of the assets of the given release
pub fn github_get_assets_for_version_url<GI: GithubInformation>(
    info: &GI
) -> Result<String, String> {
    let url = format!(
        "https://github.com/{}/{}/releases",
        info.owner(),
        info.project()
    );

    let assets = find_release(info.version_name(), |page| {
        let mut html = String::new();
        network::download(&format!("{url}?page={page}"))?
            .read_to_string(&mut html)
            .map_err(|e| e.to_string())?;
        Ok(html)
    })?;
    assets.ok_or_else(|| format!("No download link found for {info}"))
}

/// Search the release in the pages, the most recent releases first. A page has ten of them: an
/// older release is on one of the next ones. The page after the last one has none.
fn find_release(
    version: &str,
    mut page: impl FnMut(usize) -> Result<String, String>
) -> Result<Option<String>, String> {
    let selector = Selector::parse("a.Link--primary.Link").map_err(|e| e.to_string())?;

    for number in 1..=100 {
        let document = Html::parse_document(&page(number)?);
        let mut releases = false;

        // search for the title link such as
        // <a href="/EdouardBERGE/rasm/releases/tag/v2.3.6" data-view-component="true" class="Link--primary Link">Rasm 2.3.6 - Beacon 2025</a>
        for link in document.select(&selector) {
            let Some(href) = link.attr("href").filter(|href| href.contains("/releases/tag/"))
            else {
                continue;
            };
            releases = true;
            // the release's title names the version (Rasm 2.3.6), or its tag is the version
            // (DrawnCPC 1.0.18 is tagged v1.0.18)
            if link.inner_html().contains(version) || href.ends_with(&format!("/tag/{version}")) {
                return Ok(Some(
                    format!("https://github.com{href}").replace("/tag/", "/expanded_assets/")
                ));
            }
        }

        if !releases {
            break;
        }
    }

    Ok(None)
}

#[derive(Default, bon::Builder)]
#[builder(on(String, into))]
pub struct MutiplatformUrls {
    pub linux: Option<String>,
    pub windows: Option<String>,
    pub macos: Option<String>,
    pub haiku: Option<String>
}

impl MutiplatformUrls {
    pub fn unique_url(url: &str) -> Self {
        MutiplatformUrls::builder()
            .linux(url)
            .windows(url)
            .macos(url)
            .haiku(url)
            .build()
    }

    pub fn target_os_url(&self) -> Option<&String> {
        #[cfg(target_os = "windows")]
        return self.windows.as_ref();
        #[cfg(target_os = "macos")]
        return self.macos.as_ref();
        #[cfg(target_os = "linux")]
        return self.linux.as_ref();
        #[cfg(target_os = "haiku")]
        return self.haiku.as_ref();
    }
}

pub trait CompilableInformation {
    /// Returns the list of commands to execute for the target os
    fn target_os_commands(&self) -> Option<&'static [&'static [&'static str]]>;

    /// Produces the function that executes the list of commands
    fn target_os_compiler<E: EventObserver>(&self) -> Option<Compiler<E>> {
        if let Some(commands) = self.target_os_commands() {
            let install: Box<CompilerFn<E>> =
                Box::new(|_path: &Utf8Path, o: &E| -> Result<(), String> {
                    for command in commands.iter() {
                        ExternRunner::default().inner_run(command, o)?;
                    }
                    Ok(())
                });
            let install = Compiler::from(install);
            Some(install)
        }
        else {
            None
        }
    }
}

pub trait DownloadableInformation {
    fn target_os_archive_format(&self) -> ArchiveFormat;
    fn target_os_postinstall<E: EventObserver>(&self) -> Option<PostInstall<E>> {
        None
    }
}

pub trait StaticInformation: DownloadableInformation {
    fn static_download_urls(&self) -> &'static MutiplatformUrls;

    fn target_os_url(&self) -> Option<&'static str> {
        self.static_download_urls()
            .target_os_url()
            .map(|s| s.as_str())
    }

    fn target_os_url_generator(&self) -> UrlGenerator {
        let url = self.target_os_url();
        let deferred: Box<dyn Fn() -> Result<String, String>> = Box::new(move || {
            url.ok_or_else(|| "No download url for current OS".to_string())
                .map(|s| s.to_owned())
        });
        deferred.into()
    }
}

pub trait ExecutableInformation {
    fn target_os_folder(&self) -> &'static str;
    fn target_os_exec_fname(&self) -> &'static str;
    fn target_os_run_in_dir(&self) -> RunInDir {
        RunInDir::default()
    }
}

pub trait DynamicUrlInformation: DownloadableInformation + Clone + 'static {
    fn dynamic_download_urls(&self) -> Result<MutiplatformUrls, String>;

    fn target_os_url_generator(&self) -> UrlGenerator {
        let cloned: Self = self.clone();
        let deferred: Box<dyn Fn() -> Result<String, String>> =
            Box::new(move || -> Result<String, String> {
                let inside: Self = cloned.clone();
                let urls = inside.dynamic_download_urls()?;
                urls.target_os_url().cloned().ok_or_else(|| {
                    format!(
                        "no download address for this OS ({}): the tool is not published for it, \
                             or its download page no longer lists a build for it",
                        std::env::consts::OS
                    )
                })
            });
        deferred.into()
    }
}

pub trait GithubInformation: DownloadableInformation + Display + Clone + 'static {
    fn project(&self) -> &'static str;
    fn owner(&self) -> &'static str;
    /// The name to search to obtain the assets link
    fn version_name(&self) -> &'static str;
    fn linux_key(&self) -> Option<&'static str> {
        None
    }
    fn windows_key(&self) -> Option<&'static str> {
        None
    }
    fn macos_key(&self) -> Option<&'static str> {
        None
    }

    // specific implementation of github
    fn target_os_url_generator(&self) -> UrlGenerator {
        let cloned = self.clone();
        let deferred: Box<dyn Fn() -> Result<String, String>> =
            Box::new(move || -> Result<String, String> {
                let inside = cloned.clone();
                let urls = inside.github_download_urls()?;
                urls.target_os_url().cloned().ok_or_else(|| {
                    format!(
                        "no download address for this OS ({}): the tool is not published for it, \
                             or its download page no longer lists a build for it",
                        std::env::consts::OS
                    )
                })
            });
        deferred.into()
    }

    fn github_download_urls(&self) -> Result<MutiplatformUrls, String> {
        let mut content = network::download(&github_get_assets_for_version_url(self)?)?;
        let mut html = String::default();
        content
            .read_to_string(&mut html)
            .map_err(|e| e.to_string())?;
        let document = Html::parse_document(&html);
        let selector = Selector::parse("a")
            .map_err(|e| e.to_string())
            .map_err(|e| e.to_string())?;

        let mut map = BTreeMap::new();
        for element in document.select(&selector) {
            let name = element.text().collect::<String>();
            let name = name
                .replace("\n", "")
                .replace("\t", " ")
                .replace("    ", " ");
            let name = name.trim();
            map.insert(name.to_owned(), element.attr("href").unwrap().trim());
        }

        let mut urls = MutiplatformUrls::default();

        if let Some(key) = self.linux_key() {
            urls.linux = Some(format!(
                "{}{}",
                GITHUB_URL,
                map.get(key).ok_or_else(|| {
                    format!(
                        "'{}' not found among {}",
                        key,
                        map.keys().map(|s| format!("'{s}'")).join(", ")
                    )
                })?
            ));
        }
        if let Some(key) = self.windows_key() {
            urls.windows = Some(format!(
                "{}{}",
                GITHUB_URL,
                map.get(key).ok_or_else(|| {
                    format!(
                        "'{}' not found among {}",
                        key,
                        map.keys().map(|s| format!("'{s}'")).join(", ")
                    )
                })?
            ));
        }
        if let Some(key) = self.macos_key() {
            urls.macos = Some(format!(
                "{}{}",
                GITHUB_URL,
                map.get(key).ok_or_else(|| {
                    format!(
                        "'{}' not found among {}",
                        key,
                        map.keys().map(|s| format!("'{s}'")).join(", ")
                    )
                })?
            ));
        }

        Ok(urls)
    }
}

impl<G> From<&G> for UrlGenerator
where G: GithubInformation
{
    fn from(g: &G) -> Self {
        g.target_os_url_generator()
    }
}

pub trait HasConfiguration {
    fn configuration<E: EventObserver + 'static>(&self) -> DelegateApplicationDescription<E>;
}

pub trait GithubCompilableApplication:
    CompilableInformation + ExecutableInformation + GithubInformation + Default
{
    fn configuration<E: EventObserver>(&self) -> DelegateApplicationDescription<E> {
        DelegateApplicationDescription::builder()
            .download_fn_url(self) // we assume a modern CPU
            .folder(self.target_os_folder())
            .archive_format(self.target_os_archive_format())
            .exec_fname(self.target_os_exec_fname())
            .maybe_compile(self.target_os_compiler())
            .in_dir(self.target_os_run_in_dir())
            .maybe_post_install(self.target_os_postinstall())
            .build()
    }
}

pub trait GithubCompiledApplication: ExecutableInformation + GithubInformation + Default {
    fn configuration<E: EventObserver>(&self) -> DelegateApplicationDescription<E> {
        DelegateApplicationDescription::builder()
            .download_fn_url(self) // we assume a modern CPU
            .folder(self.target_os_folder())
            .archive_format(self.target_os_archive_format())
            .exec_fname(self.target_os_exec_fname())
            .in_dir(self.target_os_run_in_dir())
            .maybe_post_install(self.target_os_postinstall())
            .build()
    }
}

pub trait InternetStaticCompiledApplication: StaticInformation + ExecutableInformation {
    fn configuration<E: EventObserver>(&self) -> DelegateApplicationDescription<E> {
        DelegateApplicationDescription::builder()
            .download_fn_url(self.target_os_url_generator())
            .folder(self.target_os_folder())
            .archive_format(self.target_os_archive_format())
            .exec_fname(self.target_os_exec_fname())
            .in_dir(self.target_os_run_in_dir())
            .maybe_post_install(self.target_os_postinstall())
            .build()
    }
}

pub trait InternetDynamicCompiledApplication:
    DynamicUrlInformation + ExecutableInformation + Default
{
    fn configuration<E: EventObserver>(&self) -> DelegateApplicationDescription<E> {
        DelegateApplicationDescription::builder()
            .download_fn_url(self.target_os_url_generator())
            .folder(self.target_os_folder())
            .archive_format(self.target_os_archive_format())
            .exec_fname(self.target_os_exec_fname())
            .in_dir(self.target_os_run_in_dir())
            .maybe_post_install(self.target_os_postinstall())
            .build()
    }
}

#[derive(Clone)]
pub struct UrlGenerator(Rc<Box<dyn Fn() -> Result<String, String>>>);

impl From<Box<dyn Fn() -> String>> for UrlGenerator {
    fn from(value: Box<dyn Fn() -> String>) -> Self {
        let wrap = Box::new(move || Ok(value()));
        Self(Rc::new(wrap))
    }
}

impl From<Box<dyn Fn() -> Result<String, String>>> for UrlGenerator {
    fn from(value: Box<dyn Fn() -> Result<String, String>>) -> Self {
        Self(Rc::new(value))
    }
}

impl From<String> for UrlGenerator {
    fn from(value: String) -> Self {
        Self(Rc::new(Box::new(move || Ok(value.clone()))))
    }
}

impl From<&str> for UrlGenerator {
    fn from(value: &str) -> Self {
        let value = value.to_owned();
        value.into()
    }
}

impl Deref for UrlGenerator {
    type Target = Box<dyn Fn() -> Result<String, String>>;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

/// A per-target-OS compile step: given the install directory, run whatever
/// builds the tool in place.
pub type CompilerFn<E> = dyn Fn(&Utf8Path, &E) -> Result<(), String>;

#[derive(Clone)]
pub struct Compiler<E>(Rc<Box<CompilerFn<E>>>);
impl<E> From<Box<CompilerFn<E>>> for Compiler<E> {
    fn from(value: Box<CompilerFn<E>>) -> Self {
        Self(Rc::new(value))
    }
}

impl<E> Deref for Compiler<E> {
    type Target = Box<CompilerFn<E>>;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

/// A step run once installation has finished, given the description of what
/// was just installed.
pub type PostInstallFn<E> = dyn Fn(&DelegateApplicationDescription<E>, &E) -> Result<(), String>;

#[derive(Clone)]
pub struct PostInstall<E: EventObserver>(Rc<Box<PostInstallFn<E>>>);

impl<E: EventObserver> From<Box<PostInstallFn<E>>> for PostInstall<E> {
    fn from(value: Box<PostInstallFn<E>>) -> Self {
        Self(Rc::new(value))
    }
}

impl<E: EventObserver> Deref for PostInstall<E> {
    type Target = Box<PostInstallFn<E>>;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

#[derive(Clone, Debug)]
pub enum ArchiveFormat {
    Raw,
    Tar,
    TarGz,
    TarXz,
    Zip,
    #[cfg(feature = "archive-7z")]
    SevenZ
}

#[derive(Builder, Clone)]
pub struct DelegateApplicationDescription<E: EventObserver> {
    #[builder(into)]
    pub download_fn_url: UrlGenerator,
    pub folder: &'static str,
    pub exec_fname: &'static str,
    /// Where a `Raw` download is saved, relative to the cache folder, when it is
    /// not the executable itself (a macOS dmg, which must not land inside the
    /// bundle it is about to be unpacked into). Defaults to `exec_fname`.
    pub download_fname: Option<&'static str>,
    pub archive_format: ArchiveFormat,
    #[builder(into)]
    pub compile: Option<Compiler<E>>,
    #[builder(into)]
    pub post_install: Option<PostInstall<E>>,
    /// Replaces the whole download + unpack + compile: for a tool that cannot be downloaded (it is
    /// built from a checkout). Called with the install folder, which it must fill, `exec_fname` included.
    #[builder(into)]
    pub custom_install: Option<Compiler<E>>,
    #[builder(default=RunInDir::CurrentDir)]
    pub in_dir: RunInDir
}

impl<E: EventObserver> Debug for DelegateApplicationDescription<E> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DelegateApplicationDescription")
            .field("folder", &self.folder)
            .field("exec_fname", &self.exec_fname)
            .field("archive_format", &self.archive_format)
            .field("in_dir", &self.in_dir)
            .finish()
    }
}

pub fn base_cache_folder() -> Utf8PathBuf {
    let proj_dirs = ProjectDirs::from("net.cpcscene", "benediction", "bnd build").unwrap();
    Utf8Path::from_path(proj_dirs.cache_dir())
        .unwrap()
        .to_owned()
}

pub fn clear_base_cache_folder() -> std::io::Result<()> {
    fs_err::remove_dir_all(base_cache_folder())
}

impl<E: EventObserver> DelegateApplicationDescription<E> {
    pub fn is_cached(&self) -> bool {
        self.cache_folder().exists()
    }

    pub fn cache_folder(&self) -> Utf8PathBuf {
        let base_cache = base_cache_folder();

        if !base_cache.exists() {
            fs_err::create_dir_all(&base_cache).unwrap();
        }

        base_cache.join(self.folder)
    }

    pub fn exec_fname(&self) -> Utf8PathBuf {
        self.cache_folder().join(self.exec_fname)
    }

    pub fn install(&self, o: &E) -> Result<(), String> {
        self.inner_install(o).map_err(|e| {
            // a half-installed tool must not look installed
            let _ = fs_err::remove_dir_all(self.cache_folder());
            e
        })
    }

    fn inner_install(&self, o: &E) -> Result<(), String> {
        // get the file
        let dest = self.cache_folder();

        if let Some(install) = &self.custom_install {
            fs_err::create_dir_all(&dest).map_err(|e| e.to_string())?;
            install(&dest, o)?;
            return if let Some(post_install) = &self.post_install {
                post_install(self, o)
            }
            else {
                Ok(())
            };
        }

        let mut input = self.download(o)?;

        // uncompress it
        match self.archive_format {
            ArchiveFormat::Raw => {
                let target = self.download_fname.map_or_else(|| self.exec_fname(), |f| dest.join(f));
                o.emit_stdout(&format!(">> Save to {target}\n"));
                let mut buffer = Vec::new();
                input.read_to_end(&mut buffer).unwrap();
                fs_err::create_dir_all(&dest).map_err(|e| e.to_string())?;
                fs_err::write(&target, &buffer).map_err(|e| e.to_string())?;
            },
            ArchiveFormat::Tar => {
                o.emit_stdout(">> Open tar archive\n");
                let mut archive = Archive::new(input);
                archive.unpack(dest.clone()).map_err(|e| e.to_string())?;
            },
            ArchiveFormat::TarGz => {
                o.emit_stdout(">> Open targz archive\n");
                let gz = GzDecoder::new(input);
                let mut archive = Archive::new(gz);
                archive.unpack(dest.clone()).map_err(|e| e.to_string())?;
            },
            ArchiveFormat::TarXz => {
                o.emit_stdout(">> Open tarxz archive\n");
                let xz = XzDecoder::new(input);
                let mut archive = Archive::new(xz);
                archive.unpack(dest.clone()).map_err(|e| e.to_string())?;
            },
            ArchiveFormat::Zip => {
                o.emit_stdout(">> Unzip archive\n");
                let mut buffer = Vec::new();
                input.read_to_end(&mut buffer).unwrap();
                let mut archive =
                    zip::ZipArchive::new(Cursor::new(buffer)).map_err(|e| e.to_string())?;
                archive
                    .extract_unwrapped_root_dir(
                        dest.as_std_path(),
                        zip::read::root_dir_common_filter
                    )
                    .map_err(|e| e.to_string())?;
            },
            #[cfg(feature = "archive-7z")]
            ArchiveFormat::SevenZ => {
                o.emit_stdout(">> Open 7z archive\n");
                let mut buffer = Vec::new();
                input.read_to_end(&mut buffer).unwrap();
                sevenz_rust2::decompress(Cursor::new(buffer), dest.as_std_path())
                    .map_err(|e| e.to_string())?;
            }
        }

        if let Some(compile) = &self.compile {
            o.emit_stdout(">> Compile program\n");

            let cwd = std::env::current_dir()
                .map_err(|e| format!("Unable to get the current working directory {e}.\n"))?;
            std::env::set_current_dir(&dest)
                .map_err(|e| format!("Unable to set the current working directory {e}.\n"))?;
            let res = compile(&dest, o);
            std::env::set_current_dir(&cwd)
                .map_err(|e| format!("Unable to set the current working directory {e}.\n"))?;
            res
        }
        else {
            Ok(())
        }?;

        if let Some(post_install) = &self.post_install {
            o.emit_stdout(">> Apply post-installation\n");
            post_install(self, o)
        }
        else {
            Ok(())
        }
    }

    /// What went wrong tells which tool it was, and where: the sites these
    /// tools come from change their pages and their file names without notice,
    /// and "no download address" alone does not say what to look at.
    fn download(&self, o: &E) -> Result<Box<dyn Read + Send + Sync>, String> {
        let tool = self.folder;
        let url = self.download_fn_url.deref()().map_err(|e| {
            format!(
                "Unable to find where to download {tool} from: {e}. The site it comes from may \
                 have changed - `cpclib-runner`'s `download_audit` test shows what each tool \
                 resolves to."
            )
        })?;
        o.emit_stdout(&format!(">> Download file {url}\n"));
        network::download(&url).map_err(|e| {
            format!(
                "Unable to download {tool} from {url}: {e}. If this address is gone (a 404), \
                 the tool has probably been republished elsewhere."
            )
        })
    }
}

#[derive(Debug)]
pub struct DelegatedRunner<E: EventObserver> {
    /// The description of the application to run
    pub app: DelegateApplicationDescription<E>,
    /// The command line
    pub cmd: String,
    /// Weither if the gui must be hidden or not
    pub transparent: bool
}

impl<E: EventObserver> DelegatedRunner<E> {
    pub fn new(app: DelegateApplicationDescription<E>, cmd: String) -> Self {
        Self {
            app,
            cmd,
            transparent: false
        }
    }

    #[cfg(feature = "transparent-x11")]
    pub fn new_transparent(app: DelegateApplicationDescription<E>, cmd: String) -> Self {
        Self {
            app,
            cmd,
            transparent: true
        }
    }
}

impl<E: EventObserver> Runner for DelegatedRunner<E> {
    type EventObserver = E;

    fn inner_run<S: AsRef<str>>(&self, itr: &[S], o: &E) -> Result<(), String> {
        self.inner_run_redirected(itr, o, None, None)
    }

    fn inner_run_with_stdin<S: AsRef<str>>(
        &self,
        itr: &[S],
        o: &E,
        stdin: Option<TaskStdin>
    ) -> Result<(), String> {
        self.inner_run_redirected(itr, o, stdin, None)
    }

    fn inner_run_redirected<S: AsRef<str>>(
        &self,
        itr: &[S],
        o: &E,
        stdin: Option<TaskStdin>,
        stdout: Option<TaskStdout>
    ) -> Result<(), String> {
        let cfg = &self.app;

        // ensure the emulator exists
        if !cfg.is_cached() {
            o.emit_stdout("> Install application\n");
            let res = cfg.install(o);
            if let Err(res) = res {
                dbg!("Need to leave");
                return Err(res);
            }
        }
        assert!(cfg.is_cached());

        // Build the command
        let mut command = Vec::with_capacity(1 + itr.len());
        let fname = cfg.exec_fname();

        #[cfg(target_os = "linux")]
        {
            if fname.as_str().to_lowercase().ends_with(".exe") {
                command.push("wine");
            }
        }

        command.push(fname.as_str());

        for arg in itr.iter() {
            command.push(arg.as_ref());
        }

        // Delegate it to the appropriate luncher
        #[cfg(feature = "transparent-x11")]
        let runner = if self.transparent {
            ExternRunner::<E>::new_transparent(cfg.in_dir)
        }
        else {
            ExternRunner::<E>::new(cfg.in_dir)
        };
        #[cfg(not(feature = "transparent-x11"))]
        let runner = ExternRunner::<E>::new(cfg.in_dir);
        runner.inner_run_redirected(&command, o, stdin, stdout)
    }

    fn get_command(&self) -> &str {
        &self.cmd
    }
}

/// Write a tiny `cat`-alike shell script used as the pre‑placed delegated
/// binary. It prints each readable file to stdout and reports an unreadable
/// one to stderr with a nonzero exit — the exact shape this test asserts on,
/// so the test does not depend on a system `cat` that differs across platforms
/// (macOS keeps it at `/bin/cat` and refuses to run it from arbitrary paths).
#[cfg(all(test, unix))]
fn write_cat_replacement(dest: &Utf8Path) -> std::io::Result<()> {
    let script = r#"#!/bin/sh
while [ "$#" -gt 0 ]; do
    if [ -r "$1" ]; then
        while IFS= read -r line || [ -n "$line" ]; do
            printf '%s\n' "$line"
        done < "$1"
    else
        printf 'cat: %s: No such file or directory\n' "$1" >&2
        exit 1
    fi
    shift
done
"#;
    fs_err::write(dest, script)?;
    let mut perms = fs_err::metadata(dest)?.permissions();
    use std::os::unix::fs::PermissionsExt;
    perms.set_mode(0o755);
    fs_err::set_permissions(dest, perms)?;
    Ok(())
}

#[cfg(test)]
#[cfg(unix)]
mod delegated_stdin_tests {
    use cpclib_common::event::CapturingObserver;

    use super::*;
    use crate::runner::exec::TaskStdin;

    /// Regression guard for a real bug: `DelegatedRunner::inner_run`
    /// (used by every Delegated task kind - rasm, vasm, grafx2, vlink, ...)
    /// used to call `ExternRunner::inner_run` directly, bypassing the
    /// stdin-aware/non-PTY path added for redirection and piping. Under a
    /// PTY, stdout and stderr get merged into a single stream - so a
    /// redirected/piped Delegated task's error output would leak into the
    /// `>`/`>>` target or the next pipe stage instead of reaching the
    /// observer's stderr separately, exactly like `extern`/`echo`/`rm`
    /// already do. Rigs a `DelegateApplicationDescription` pointing at a
    /// real, already-in-place binary (a copy of `/usr/bin/cat`) so
    /// `is_cached()` is true and no network download ever runs, then drives
    /// the real `DelegatedRunner` -> `ExternRunner` dispatch path directly.
    #[test]
    fn a_delegated_tasks_stdout_and_stderr_stay_separated_under_redirection() {
        let folder = "cpclib-runner-test-delegated-stdin-fix";
        let dest_dir = base_cache_folder().join(folder);
        fs_err::create_dir_all(&dest_dir).unwrap();
        let dest_bin = dest_dir.join("cat");
        write_cat_replacement(&dest_bin).unwrap();

        let cfg = DelegateApplicationDescription::<CapturingObserver>::builder()
            .download_fn_url("unused - is_cached() is true so this never runs")
            .folder(folder)
            .archive_format(ArchiveFormat::Raw)
            .exec_fname("cat")
            .build();
        assert!(
            cfg.is_cached(),
            "the pre-placed binary must count as cached"
        );

        let runner = DelegatedRunner::new(cfg, "cat".to_string());
        let observer = CapturingObserver::new();

        let input_dir = camino_tempfile::tempdir().unwrap();
        let input_path = input_dir.path().join("input.txt");
        fs_err::write(&input_path, "delegated content\n").unwrap();
        let missing_path = input_dir.path().join("does-not-exist.txt");

        // `cat input.txt does-not-exist.txt` with a redirected/piped-style
        // stdin context (`TaskStdin::Empty`: no real input, matching what
        // `execute_pipe` passes a first stage with only a `>` redirect and
        // no `<file`) - this alone must be enough to force the non-PTY path.
        let result = runner.inner_run_with_stdin(
            &[input_path.as_str(), missing_path.as_str()],
            &observer,
            Some(TaskStdin::Empty)
        );

        assert!(result.is_err(), "cat should fail on the missing file");
        assert_eq!(
            observer.stdout_joined(),
            "delegated content\n",
            "stdout must be exactly the readable file's content, not merged with stderr"
        );
        assert!(
            !observer.get_stderr().is_empty(),
            "cat's error about the missing file must reach the observer's stderr"
        );

        let _ = fs_err::remove_dir_all(&dest_dir);
    }
}

#[cfg(test)]
mod release_pages_tests {
    use super::find_release;

    /// A page of releases as GitHub's: a title, and links that are not releases.
    fn page(releases: &[(&str, &str)]) -> String {
        let releases = releases
            .iter()
            .map(|(tag, title)| {
                format!(
                    r#"<a href="/o/p/releases/tag/{tag}" class="Link--primary Link">{title}</a>
                       <a href="/o/p/tree/{tag}" class="Link">{tag}</a>"#
                )
            })
            .collect::<String>();
        format!(r#"<a class="Link--primary Link" href="/o/p">p</a>{releases}"#)
    }

    fn find(version: &str, pages: &[String]) -> (Option<String>, usize) {
        let mut read = 0;
        let found = find_release(version, |number| {
            read = number;
            Ok(pages.get(number - 1).cloned().unwrap_or_else(|| page(&[])))
        });
        (found.unwrap(), read)
    }

    #[test]
    fn a_release_is_found_by_its_tag_or_its_title() {
        let pages = [page(&[("v2.0", "Second"), ("v1.0", "Rasm 1.0 - Beacon 2025")])];
        let url = |tag: &str| Some(format!("https://github.com/o/p/releases/expanded_assets/{tag}"));
        assert_eq!(find("v2.0", &pages), (url("v2.0"), 1));
        assert_eq!(find("Beacon", &pages), (url("v1.0"), 1));
    }

    /// konCePCja 6.4.2 left the first page when its tenth later version was released.
    #[test]
    fn an_old_release_is_on_a_next_page() {
        let pages = [page(&[("v3.0", "Third")]), page(&[("v2.0", "Second")])];
        assert_eq!(
            find("v2.0", &pages),
            (Some("https://github.com/o/p/releases/expanded_assets/v2.0".into()), 2)
        );
    }

    #[test]
    fn a_missing_release_ends_after_the_last_page() {
        let pages = [page(&[("v3.0", "Third")]), page(&[("v2.0", "Second")])];
        assert_eq!(find("v1.0", &pages), (None, 3));
    }

    #[test]
    fn a_page_that_cannot_be_read_is_an_error() {
        assert_eq!(find_release("v1.0", |_| Err("offline".into())), Err("offline".into()));
    }
}
