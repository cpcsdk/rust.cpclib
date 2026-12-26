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

        // The archive's program is for Linux x86_64 only: it is built from the sources beside it.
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
                // not "2cdt", where the version of 2010 is already installed for some
                .folder("2cdt-2020")
                .archive_format(ArchiveFormat::Zip)
                .exec_fname("2cdt")
                .post_install(post_install)
                .build()
        }
    }
}

/// 2cdt by Kevin Thacker, in its version of July 2010: the last one published with a Windows
/// program. From <https://cpcrulez.fr/emulateurs_UTIL-CDT-samp2cdt.htm> (cpctech.cpcwiki.de no longer
/// serves it).
#[cfg(target_os = "windows")]
const TWO_CDT_URL: &str = "https://cpcrulez.fr/d/1148707";

/// The sources of 2020, posted on the CPCWiki forum. The version of 2010 crashes with `-m 3`.
#[cfg(not(target_os = "windows"))]
const TWO_CDT_URL: &str =
    "https://forum.cpcwiki.eu/uploads/short-url/tzCbDOdQDzO5SDZHGRbCRn2teCc.zip";

/// Makes the sources of 2020 compile.
#[cfg(not(target_os = "windows"))]
fn patch_source(source: &str) -> String {
    source
        // the DOS/Windows header, taken when UNIX is not defined; UNIX takes sys/io.h (port I/O),
        // which is neither needed nor available everywhere
        .replace("#include <io.h>", "#include <unistd.h>")
        // a note of the author, left outside a comment
        .replace("\n;; dc,da", "\n// ;; dc,da")
}

/// Compile the sources into `2cdt`, replacing the archive's program.
#[cfg(not(target_os = "windows"))]
fn build_from_sources(cache_folder: &cpclib_common::camino::Utf8Path) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    use std::process::Command;

    let src_folder = cache_folder.join("src");

    let source_file = src_folder.join("2cdt.c");
    let source = fs_err::read(&source_file).map_err(|e| e.to_string())?;
    fs_err::write(&source_file, patch_source(&String::from_utf8_lossy(&source)))
        .map_err(|e| e.to_string())?;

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
        // gnu89, and no complaint about pointers: recent compilers refuse what these sources do
        let output = Command::new(compiler)
            .args(["-std=gnu89", "-Wno-incompatible-pointer-types", "-O2"])
            .args(["2cdt.c", "tzxfile.c", "opth.c", "-o"])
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

#[cfg(all(test, not(target_os = "windows")))]
mod test {
    use super::patch_source;

    #[test]
    fn the_sources_are_repaired() {
        let source = "#ifdef UNIX\r\n#include <sys/io.h>\r\n#else\r\n#include <io.h>\r\n#endif\r\n\t\r\n;; dc,da, e2, de\r\n\tfor (;;) x;\r\n";
        assert_eq!(
            patch_source(source),
            "#ifdef UNIX\r\n#include <sys/io.h>\r\n#else\r\n#include <unistd.h>\r\n#endif\r\n\t\r\n// ;; dc,da, e2, de\r\n\tfor (;;) x;\r\n"
        );
    }
}
