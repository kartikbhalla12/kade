//! Makes the `gh` command in Kade's terminals and chats use the GitHub account of the repository it
//! runs in. Kade's own `gh` (`main.rs`) comes first in their PATH, and starts the real one.

use anyhow::{Context as _, Result};
use collections::HashMap;
use std::{
    ffi::{OsStr, OsString},
    path::{Path, PathBuf},
};

const PROGRAM_NAME: &str = if cfg!(windows) { "gh.exe" } else { "gh" };
/// Not called `gh`, because it lies next to Kade, which can be in the PATH of other programs.
const BUNDLED_NAME: &str = if cfg!(windows) {
    "kade-gh.exe"
} else {
    "kade-gh"
};

/// Holds nothing but Kade's `gh`, so that it hides no other program.
fn folder() -> PathBuf {
    paths::data_dir().join("github_cli")
}

const USER_ZDOTDIR_VARIABLE: &str = "GITHUB_CLI_USER_ZDOTDIR";

/// Where zsh starts in a terminal. Not inside `folder`, which is in the PATH.
fn zsh_folder() -> PathBuf {
    paths::data_dir().join("github_cli_zsh")
}

/// Puts Kade's `gh` into its folder. Reads and writes files, so it should run in the background.
pub fn install() -> Result<()> {
    let app = std::env::current_exe()?;
    let app_folder = app.parent().context("the app has no folder")?;
    let bundled = [
        app_folder.join(BUNDLED_NAME),
        app_folder.join("tools").join(BUNDLED_NAME),
    ]
    .into_iter()
    .find(|path| path.is_file());
    match bundled {
        Some(bundled) => {
            install_into(&folder(), &bundled)?;
            if cfg!(unix) {
                install_zshenv(&zsh_folder(), &folder())?;
            }
            Ok(())
        }
        // Only bundles always have it.
        None => {
            log::info!("{BUNDLED_NAME} is missing, so gh does not follow the project's account");
            Ok(())
        }
    }
}

fn install_into(folder: &Path, bundled: &Path) -> Result<()> {
    std::fs::create_dir_all(folder)?;
    for entry in std::fs::read_dir(folder)? {
        let path = entry?.path();
        // Windows can only remove one once it no longer runs.
        if path.file_name() != Some(OsStr::new(PROGRAM_NAME))
            && let Err(error) = std::fs::remove_file(&path)
        {
            log::debug!("an old gh is still in use: {error}");
        }
    }
    let program = folder.join(PROGRAM_NAME);
    let content = std::fs::read(bundled)?;
    if std::fs::read(&program).is_ok_and(|current| current == content) {
        return Ok(());
    }
    let id = std::process::id();
    let new = folder.join(format!("new-{id}"));
    std::fs::copy(bundled, &new)?;
    // Windows can't replace a program that runs, but can move it away.
    if cfg!(windows) && program.exists() {
        std::fs::rename(&program, folder.join(format!("old-{id}")))?;
    }
    std::fs::rename(&new, &program).context("could not put gh into its folder")
}

fn install_zshenv(zsh_folder: &Path, gh_folder: &Path) -> Result<()> {
    let gh_folder = gh_folder.to_str().context("the folder of gh is not text")?;
    let quoted = format!("'{}'", gh_folder.replace('\'', r"'\''"));
    let content = include_str!("zshenv.zsh").replace("{folder}", &quoted);
    let file = zsh_folder.join(".zshenv");
    if std::fs::read_to_string(&file).is_ok_and(|current| current == content) {
        return Ok(());
    }
    std::fs::create_dir_all(zsh_folder)?;
    // A shell that starts now should not read half of it.
    let new = zsh_folder.join(format!("new-{}", std::process::id()));
    std::fs::write(&new, content)?;
    std::fs::rename(&new, &file).context("could not write the startup file for zsh")
}

/// Whether `gh` follows the repository in Kade's terminals and chats.
pub fn is_installed() -> bool {
    folder().join(PROGRAM_NAME).is_file()
}

/// The PATH without Kade's own `gh`. The user's `gh` has to run with this, because it can be a script
/// that starts the next one it finds, and both would start each other forever.
pub fn path_without(path: &OsStr, own_folder: &Path) -> Option<OsString> {
    let own_folder = own_folder.canonicalize().ok();
    let folders = std::env::split_paths(path)
        .filter(|folder| own_folder.is_none() || folder.canonicalize().ok() != own_folder);
    std::env::join_paths(folders).ok()
}

/// The `gh` that the user installed.
pub fn find_gh(path: &OsStr, own_folder: &Path) -> Option<PathBuf> {
    let path = path_without(path, own_folder)?;
    which::which_in("gh", Some(path), std::env::current_dir().ok()?).ok()
}

/// The `gh` that the user installed, in the PATH of Kade itself.
pub fn gh_program() -> Option<PathBuf> {
    find_gh(&std::env::var_os("PATH")?, &folder())
}

/// Puts Kade's `gh` first in the PATH of a program that Kade starts.
pub fn add_to_environment(environment: &mut HashMap<String, String>) {
    if is_installed() {
        add_folder(environment, &folder());
    }
}

/// Like `add_to_environment`, for a terminal. Its shell reads the startup files of the user after
/// that, which can put another `gh` first again.
pub fn add_to_terminal_environment(environment: &mut HashMap<String, String>, shell: &str) {
    if is_installed() && add_folder(environment, &folder()) {
        start_zsh_in(environment, shell, &zsh_folder());
    }
}

fn start_zsh_in(environment: &mut HashMap<String, String>, shell: &str, zsh_folder: &Path) {
    // Other shells would pass the folder on to programs that write to the user's files for zsh.
    if Path::new(shell).file_name() != Some(OsStr::new("zsh"))
        || !zsh_folder.join(".zshenv").is_file()
    {
        return;
    }
    let Some(zsh_folder) = zsh_folder.to_str() else {
        return;
    };
    let user_folder = environment
        .insert("ZDOTDIR".into(), zsh_folder.into())
        .or_else(|| std::env::var("ZDOTDIR").ok())
        .filter(|user_folder| user_folder != zsh_folder);
    environment.insert(
        USER_ZDOTDIR_VARIABLE.into(),
        user_folder.unwrap_or_default(),
    );
}

/// Returns whether the folder is in the PATH.
fn add_folder(environment: &mut HashMap<String, String>, folder: &Path) -> bool {
    // Windows doesn't distinguish `PATH` from `Path`, and would only use one of them.
    let name = environment
        .keys()
        .find(|name| {
            if cfg!(windows) {
                name.eq_ignore_ascii_case("PATH")
            } else {
                *name == "PATH"
            }
        })
        .cloned()
        .unwrap_or_else(|| "PATH".into());
    let Some(path) = environment
        .get(&name)
        .map(Into::into)
        .or_else(|| std::env::var_os("PATH"))
    else {
        return false;
    };
    // Without the real one, programs should see that there is no `gh`.
    if find_gh(&path, folder).is_none() {
        return false;
    }
    let others = std::env::split_paths(&path).filter(|other| other != folder);
    let path = std::env::join_paths(std::iter::once(folder.to_path_buf()).chain(others));
    let Some(path) = path.ok().and_then(|path| path.into_string().ok()) else {
        return false;
    };
    environment.insert(name, path);
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_program(folder: &Path, content: &str) -> Result<PathBuf> {
        std::fs::create_dir_all(folder)?;
        let program = folder.join(PROGRAM_NAME);
        std::fs::write(&program, content)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755))?;
        }
        Ok(program)
    }

    #[test]
    fn test_kades_gh_comes_first_and_finds_the_real_one() -> Result<()> {
        let folder = tempfile::tempdir()?;
        let own = folder.path().join("own");
        let real = folder.path().join("real");
        write_program(&own, "own")?;
        let variable = if cfg!(windows) { "Path" } else { "PATH" };
        let real_path = real.to_str().context("path")?.to_string();

        let mut environment = HashMap::from_iter([(variable.to_string(), real_path.clone())]);
        add_folder(&mut environment, &own);
        assert_eq!(environment[variable], real_path, "there is no real gh");

        let real_program = write_program(&real, "real")?;
        add_folder(&mut environment, &own);
        let once = environment[variable].clone();
        add_folder(&mut environment, &own);
        assert_eq!(environment.len(), 1);
        assert_eq!(environment[variable], once, "only added once");
        let folders = std::env::split_paths(&once).collect::<Vec<_>>();
        assert_eq!(folders, [own.clone(), real]);
        assert_eq!(find_gh(OsStr::new(&once), &own), Some(real_program));
        assert_eq!(
            path_without(OsStr::new(&once), &own).as_deref(),
            Some(OsStr::new(&real_path))
        );
        Ok(())
    }

    /// Folders for a test with a real zsh. `own` has Kade's `gh` and `real` the one of the user,
    /// which the profile puts first.
    #[cfg(unix)]
    struct ZshTest {
        folder: tempfile::TempDir,
        zsh: String,
        own: PathBuf,
        real: PathBuf,
        home: PathBuf,
    }

    #[cfg(unix)]
    impl ZshTest {
        /// Returns `None` without zsh, which only a computer that is not a Mac can be.
        fn new() -> Result<Option<Self>> {
            let zsh = match which::which("zsh") {
                Ok(zsh) => zsh,
                Err(error) if cfg!(target_os = "macos") || std::env::var_os("CI").is_some() => {
                    return Err(error).context("this test needs zsh");
                }
                Err(_) => {
                    eprintln!("skipped, because zsh is not installed");
                    return Ok(None);
                }
            };
            let folder = tempfile::tempdir()?;
            // Quotes and spaces are allowed in the names of folders.
            let own = folder.path().join("the user's own");
            let real = folder.path().join("real");
            write_program(&own, "own")?;
            write_program(&real, "real")?;
            install_zshenv(&folder.path().join("zsh"), &own)?;
            let test = Self {
                zsh: zsh.to_str().context("path")?.to_string(),
                home: folder.path().join("home"),
                folder,
                own,
                real,
            };
            test.write_startup_files(&test.home)?;
            Ok(Some(test))
        }

        fn write_startup_files(&self, user_folder: &Path) -> Result<()> {
            std::fs::create_dir(user_folder)?;
            std::fs::write(user_folder.join(".zshenv"), "read=env\n")?;
            std::fs::write(
                user_folder.join(".zprofile"),
                format!("read+=,profile\npath=({:?} $path)\n", self.real),
            )?;
            std::fs::write(user_folder.join(".zshrc"), "read+=,rc\n")?;
            Ok(())
        }

        /// Types the commands into a terminal, and returns what they print after `result|`.
        #[allow(
            clippy::disallowed_methods,
            reason = "the test has nothing else to do while zsh runs"
        )]
        fn run(&self, user_zdotdir: Option<&Path>, commands: &str) -> Result<Vec<String>> {
            use std::{
                io::Write as _,
                process::{Command, Stdio},
            };

            let mut environment = HashMap::from_iter([
                (
                    "PATH".to_string(),
                    format!("{}:/usr/bin:/bin", self.real.display()),
                ),
                ("HOME".to_string(), self.home.display().to_string()),
                // Set in any case, so that the one of whoever runs the test doesn't matter.
                (
                    "ZDOTDIR".to_string(),
                    user_zdotdir.map_or_else(String::new, |path| path.display().to_string()),
                ),
            ]);
            assert!(add_folder(&mut environment, &self.own));
            start_zsh_in(&mut environment, &self.zsh, &self.folder.path().join("zsh"));
            let mut child = Command::new(&self.zsh)
                .args(["-l", "-i"])
                .env_clear()
                .envs(&environment)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()?;
            child
                .stdin
                .take()
                .context("stdin")?
                .write_all(commands.as_bytes())?;
            let output = String::from_utf8(child.wait_with_output()?.stdout)?;
            let results = output
                .lines()
                .filter_map(|line| Some(line.split_once("result|")?.1.to_string()))
                .collect::<Vec<_>>();
            anyhow::ensure!(!results.is_empty(), "no result in {output:?}");
            Ok(results)
        }

        fn own_gh(&self) -> String {
            self.own.join(PROGRAM_NAME).display().to_string()
        }
    }

    #[cfg(unix)]
    #[test]
    fn test_comes_first_after_the_startup_files_of_zsh() -> Result<()> {
        let Some(test) = ZshTest::new()? else {
            return Ok(());
        };
        let moved = test.folder.path().join("moved");
        test.write_startup_files(&moved)?;
        let command = "print -r -- \"result|$(whence -p gh)|$read|${ZDOTDIR-unset}|\
${GITHUB_CLI_USER_ZDOTDIR-unset}\"\nprint -rl -- \"result|\"$^path\n";
        let check = |user_zdotdir: Option<&Path>, zdotdir: &str| -> Result<()> {
            let results = test.run(user_zdotdir, command)?;
            let (result, path) = results.split_first().context("no result")?;
            assert_eq!(
                *result,
                format!("{}|env,profile,rc|{zdotdir}|unset", test.own_gh())
            );
            let own = test.own.display().to_string();
            assert_eq!(path.iter().filter(|other| **other == own).count(), 1);
            Ok(())
        };
        let moved_text = moved.display().to_string();
        check(None, "unset")?;
        check(Some(&moved), &moved_text)?;

        // The more common way to move them.
        std::fs::write(
            test.home.join(".zshenv"),
            format!("read=env\nexport ZDOTDIR={moved:?}\n"),
        )?;
        check(None, &moved_text)
    }

    #[cfg(unix)]
    #[test]
    fn test_stays_first_when_the_path_changes_in_zsh() -> Result<()> {
        let Some(test) = ZshTest::new()? else {
            return Ok(());
        };
        let own = test.own_gh();
        let print = "print -r -- \"result|$(whence -p gh)\"\n";
        let real = &test.real;
        let zshrc = test.home.join(".zshrc");

        // Such as `source ~/.zshrc`.
        let commands = format!("path=({real:?} $path)\n{print}");
        assert_eq!(test.run(None, &commands)?, [own.as_str()]);

        // direnv puts its hook first, and sets back the PATH that it found when a folder is left.
        // Other hooks run last, or replace ours.
        let set_back = format!("set_back() {{ path=({real:?} /usr/bin /bin) }}\n");
        for hooks in [
            "precmd_functions=(set_back $precmd_functions)",
            "precmd_functions+=(set_back)",
            "precmd_functions=(set_back)",
        ] {
            std::fs::write(&zshrc, format!("{set_back}{hooks}\n"))?;
            assert_eq!(
                test.run(None, &format!("{print}{print}"))?,
                [own.as_str(), own.as_str()],
                "{hooks}"
            );
        }

        // Prompts show whether the last command failed.
        std::fs::write(
            &zshrc,
            "show() { print -r -- \"result|$?\" }\nprecmd_functions+=(show)\n",
        )?;
        let commands = format!("path=({real:?} $path); false\n");
        assert_eq!(test.run(None, &commands)?, ["0", "1"]);
        Ok(())
    }

    #[test]
    fn test_only_zsh_starts_in_another_folder() -> Result<()> {
        let folder = tempfile::tempdir()?;
        let mut environment = HashMap::default();
        start_zsh_in(&mut environment, "/bin/zsh", folder.path());
        assert!(environment.is_empty(), "nothing is installed there");
        install_zshenv(folder.path(), Path::new("/own"))?;
        start_zsh_in(&mut environment, "/bin/bash", folder.path());
        assert!(environment.is_empty());
        start_zsh_in(&mut environment, "/bin/zsh", folder.path());
        assert_eq!(
            environment.get("ZDOTDIR").map(Path::new),
            Some(folder.path())
        );
        Ok(())
    }

    #[test]
    fn test_replaces_an_older_gh() -> Result<()> {
        let folder = tempfile::tempdir()?;
        let own = folder.path().join("own");
        let bundled = folder.path().join("bundled");
        for content in ["first", "second", "second"] {
            std::fs::write(&bundled, content)?;
            install_into(&own, &bundled)?;
            assert_eq!(std::fs::read_to_string(own.join(PROGRAM_NAME))?, content);
        }
        assert_eq!(std::fs::read_dir(&own)?.count(), 1, "nothing is left over");
        Ok(())
    }
}
