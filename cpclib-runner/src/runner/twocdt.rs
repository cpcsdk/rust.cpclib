use std::fmt::Display;

use crate::delegated::{ArchiveFormat, DelegateApplicationDescription};
use crate::event::EventObserver;

pub const TWO_CDT_CMD: &str = "2cdt";

#[derive(Clone, Debug, PartialEq, Eq, Hash, Default)]
pub enum TwoCdtVersion {
    #[default]
    V1
}

impl TwoCdtVersion {
    pub fn get_command(&self) -> &str {
        TWO_CDT_CMD
    }

    pub fn configuration<E: EventObserver>(&self) -> DelegateApplicationDescription<E> {
        #[cfg(target_os = "windows")]
        {
            DelegateApplicationDescription::builder()
                .download_fn_url(TWO_CDT_URL)
                .folder("2cdt")
                .archive_format(ArchiveFormat::Zip)
                .exec_fname("2cdt.exe")
                .build()
        }

        // The archive's Linux 2cdt is a 32-bit binary, which a 64-bit system
        // without the i386 libraries cannot start, and there is no macOS one:
        // both build it from the sources the archive carries.
        #[cfg(not(target_os = "windows"))]
        {
            let post_install: Box<
                dyn Fn(&DelegateApplicationDescription<E>, &E) -> Result<(), String>
            > = Box::new(
                |desc: &DelegateApplicationDescription<E>, _o: &E| -> Result<(), String> {
                    build_from_sources(&desc.cache_folder())
                }
            );

            DelegateApplicationDescription::builder()
                .download_fn_url(TWO_CDT_URL)
                .folder("2cdt")
                .archive_format(ArchiveFormat::Zip)
                .exec_fname("2cdt")
                .post_install(post_install)
                .build()
        }
    }
}

/// cpctech.cpcwiki.de no longer serves 2cdt.zip; CPCRulez has the archive
/// (2cdt by Kevin Thacker, with its sources). It sets a cookie on a first
/// redirect and expects it back, hence ureq's `cookies` feature.
const TWO_CDT_URL: &str = "http://cpcrulez.fr/f/14xk";

/// Compile src/2cdt.c and src/tzxfile.c into `2cdt`, replacing the archive's
/// 32-bit Linux binary.
#[cfg(not(target_os = "windows"))]
fn build_from_sources(cache_folder: &cpclib_common::camino::Utf8Path) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    use std::process::Command;

    let src_folder = cache_folder.join("src");

    // sys/io.h (port I/O) is neither needed nor available everywhere, and
    // io.h is the DOS/Windows header
    let source_file = src_folder.join("2cdt.c");
    let source_content = fs_err::read_to_string(&source_file).map_err(|e| e.to_string())?;
    let patched_content = source_content
        .replace("#include <sys/io.h>", "/* #include <sys/io.h> */")
        .replace("#include <io.h>", "#include <unistd.h>");
    fs_err::write(&source_file, patched_content).map_err(|e| e.to_string())?;

    // The Xcode Command Line Tools clang needs its SDK named
    #[cfg(target_os = "macos")]
    let compilers: &[(&str, &[&str])] = &[
        (
            "/Library/Developer/CommandLineTools/usr/bin/clang",
            &[
                "-isysroot",
                "/Library/Developer/CommandLineTools/SDKs/MacOSX.sdk"
            ]
        ),
        ("/usr/bin/clang", &[]),
        ("cc", &[])
    ];
    #[cfg(not(target_os = "macos"))]
    let compilers: &[(&str, &[&str])] = &[("cc", &[]), ("gcc", &[]), ("clang", &[])];

    let compiled_binary = cache_folder.join("2cdt.compiled");
    let mut compilation_result = Err("No C compiler found (tried cc, gcc and clang)".to_string());
    for (compiler, extra_args) in compilers {
        // gnu89: the sources call functions they never declare, which GCC 14
        // and recent clang refuse in later standards. getopt comes from the
        // C library.
        let output = Command::new(compiler)
            .args(["-std=gnu89", "-O2", "2cdt.c", "tzxfile.c", "-o"])
            .arg(compiled_binary.as_str())
            .args(*extra_args)
            .current_dir(&src_folder)
            .output();
        match output {
            Ok(output) if output.status.success() => {
                compilation_result = Ok(());
                break;
            },
            Ok(output) => {
                let stderr = String::from_utf8_lossy(&output.stderr);
                compilation_result = Err(format!("Compilation of 2cdt failed: {stderr}"));
                break; // Found the compiler but it failed, don't try others
            },
            Err(_) => continue // Compiler not found, try next one
        }
    }
    compilation_result?;

    let target_path = cache_folder.join("2cdt");
    fs_err::remove_file(&target_path).ok(); // Ignore error if file doesn't exist
    fs_err::rename(&compiled_binary, &target_path)
        .map_err(|e| format!("Failed to move compiled binary: {e}"))?;

    let mut perms = fs_err::metadata(&target_path)
        .map_err(|e| e.to_string())?
        .permissions();
    perms.set_mode(0o755);
    fs_err::set_permissions(&target_path, perms).map_err(|e| e.to_string())
}

impl Display for TwoCdtVersion {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "2cdt")
    }
}
