//! The keeper: a small `sh` beside this process that ends what it started when it ends, however
//! it ends.
//!
//! Every child leads a process group of its own (see `process`), so nothing ends it when this
//! process is terminated or killed: FFmpeg rendered on to the end of its part and the folder of
//! parts stayed beside the output (measured with 0.7.0). Rust installs no signal handler without
//! `unsafe`, so the work is done outside: the first child, or the first temporary folder, starts
//! `/bin/sh` in a group of its own, ignoring the signals a terminal sends, with a pipe on its
//! stdin. It is told each group a child leads (`+g<pgid>`) and each temporary folder or file
//! (`+d<path>`), and again when they are gone (`-g`, `-d`). When this process ends, the pipe's
//! only writer is gone and the keeper reads end-of-file: it kills the groups still listed,
//! removes what is still listed, and ends. A process that ends normally has struck everything
//! off by then.
//!
//! Reused ids: a group is struck off when its leader has been reaped (dropping its [`Group`]),
//! so a listed id names a process that runs or a zombie, whose id the system does not give to
//! another. Only a process killed in the moment between the reaping and the write of `-g` lists
//! a free id, and that id would have to be taken at once by a new group leader to be hit. The
//! state is a multiset, so a pid reused before the old `-g` was written is struck off once.
//!
//! Every spawn of `process` holds the keeper's lock, so no child is forked while the keeper's pipe
//! exists without its close-on-exec flag (a child that inherited it would keep the keeper
//! waiting). A keeper that died is started again, and told everything still listed.
//!
//! Windows has no process groups, and a child there outlives its parent: ending it with the
//! parent needs a Job object (`JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`), which only FFI reaches. There
//! the keeper does nothing; a server whose client is gone still cancels its work (`cinecut-mcp`).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::{Mutex, MutexGuard};

/// The keeper's program (POSIX `sh`: dash, bash and the BSD shells). Lines that are not of the
/// four forms, ids that are not plain numbers above 1 and relative paths are ignored.
#[cfg_attr(not(unix), allow(dead_code, reason = "Unix only"))]
pub(crate) const SCRIPT: &str = r#"trap '' HUP INT QUIT TERM PIPE
set -f
nl='
'
g=' '
d=$nl
while IFS= read -r l; do
  v=${l#??}
  case $l in
  +g*) case $v in ''|*[!0-9]*) ;; *) g="$g$v " ;; esac ;;
  -g*) case $g in *" $v "*) g="${g%%" $v "*} ${g#*" $v "}" ;; esac ;;
  +d/*) d="$d$v$nl" ;;
  -d*) case $d in *"$nl$v$nl"*) d="${d%%"$nl$v$nl"*}$nl${d#*"$nl$v$nl"}" ;; esac ;;
  esac
done
for p in $g; do
  [ "$p" -gt 1 ] 2>/dev/null && kill -s KILL -- "-$p" 2>/dev/null
done
IFS=$nl
for p in $d; do
  [ -n "$p" ] || continue
  rm -rf -- "$p" 2>/dev/null || { sleep 1; rm -rf -- "$p" 2>/dev/null; }
done
"#;

#[derive(Default)]
struct Keeper {
    #[cfg(unix)]
    proc: Option<(Child, std::process::ChildStdin)>,
    /// Listed groups, with how often each is listed.
    groups: BTreeMap<u32, usize>,
    /// Listed folders and files (absolute, without a line break).
    dirs: BTreeMap<PathBuf, usize>,
}

static KEEPER: Mutex<Option<Keeper>> = Mutex::new(None);

fn keeper() -> MutexGuard<'static, Option<Keeper>> {
    KEEPER.lock().unwrap_or_else(|e| e.into_inner())
}

/// Spawns `cmd` (which starts a process group of its own on Unix) and lists its group with the
/// keeper until the returned [`Group`] is dropped, which must happen after the child was reaped.
pub(crate) fn spawn(cmd: &mut Command) -> std::io::Result<(Child, Group)> {
    let mut k = keeper();
    let child = cmd.spawn()?;
    let id = child.id();
    let k = k.get_or_insert_with(Keeper::default);
    *k.groups.entry(id).or_default() += 1;
    k.tell(format!("+g{id}\n").as_bytes());
    Ok((child, Group(id)))
}

/// A child's group, listed with the keeper while this lives.
#[derive(Debug)]
pub(crate) struct Group(u32);

impl Drop for Group {
    fn drop(&mut self) {
        let mut k = keeper();
        let Some(k) = k.as_mut() else { return };
        if let Some(n) = k.groups.get_mut(&self.0) {
            *n -= 1;
            if *n == 0 {
                k.groups.remove(&self.0);
            }
        }
        k.tell(format!("-g{}\n", self.0).as_bytes());
    }
}

/// A temporary folder or file, listed with the keeper while this lives: removed by the keeper if
/// this process ends before it is dropped. Drop it after removing what it names.
#[derive(Debug)]
pub(crate) struct Listed(Option<PathBuf>);

impl Listed {
    pub(crate) fn path(path: &Path) -> Listed {
        // A path with a line break cannot be told (folders beside an output are still swept).
        let Some(path) = std::path::absolute(path)
            .ok()
            .filter(|p| !p.as_os_str().as_encoded_bytes().contains(&b'\n'))
        else {
            return Listed(None);
        };
        let mut k = keeper();
        let k = k.get_or_insert_with(Keeper::default);
        *k.dirs.entry(path.clone()).or_default() += 1;
        k.tell(&line(b"+d", &path));
        Listed(Some(path))
    }
}

impl Drop for Listed {
    fn drop(&mut self) {
        let Some(path) = self.0.take() else { return };
        let mut k = keeper();
        let Some(k) = k.as_mut() else { return };
        if let Some(n) = k.dirs.get_mut(&path) {
            *n -= 1;
            if *n == 0 {
                k.dirs.remove(&path);
            }
        }
        k.tell(&line(b"-d", &path));
    }
}

fn line(tag: &[u8], path: &Path) -> Vec<u8> {
    let mut l = tag.to_vec();
    l.extend_from_slice(path.as_os_str().as_encoded_bytes());
    l.push(b'\n');
    l
}

impl Keeper {
    /// Sends a line; a keeper that is missing or gone is started (again) and told the whole
    /// state, which already holds the line's change. Failures leave the work unprotected but
    /// never fail it.
    #[cfg(unix)]
    fn tell(&mut self, l: &[u8]) {
        use std::io::Write;
        if let Some((_, input)) = &mut self.proc
            && input.write_all(l).is_ok()
        {
            return;
        }
        if let Some((mut child, input)) = self.proc.take() {
            drop(input);
            let _ = child.kill();
            let _ = child.wait();
        }
        let Ok(mut proc) = start() else { return };
        let mut all = Vec::new();
        for (g, n) in &self.groups {
            for _ in 0..*n {
                all.extend_from_slice(format!("+g{g}\n").as_bytes());
            }
        }
        for (d, n) in &self.dirs {
            for _ in 0..*n {
                all.extend_from_slice(&line(b"+d", d));
            }
        }
        if proc.1.write_all(&all).is_ok() {
            self.proc = Some(proc);
        } else {
            drop(proc.1);
            let _ = proc.0.kill();
            let _ = proc.0.wait();
        }
    }

    #[cfg(not(unix))]
    fn tell(&mut self, _: &[u8]) {}
}

#[cfg(unix)]
fn start() -> std::io::Result<(Child, std::process::ChildStdin)> {
    use std::os::unix::process::CommandExt;
    use std::process::Stdio;
    let mut child = Command::new("/bin/sh")
        .args(["-c", SCRIPT, "cinecut-keeper"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()?;
    match child.stdin.take() {
        Some(input) => Ok((child, input)),
        None => {
            let _ = child.kill();
            let _ = child.wait();
            Err(std::io::Error::other("no stdin for the keeper"))
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    #![allow(clippy::unwrap_used, reason = "tests")]

    use super::*;
    use std::io::Write;
    use std::os::unix::process::CommandExt;
    use std::process::Stdio;
    use std::time::{Duration, Instant};

    fn alive(pid: u32) -> bool {
        // `kill -0` succeeds for a process that exists (a zombie included: these are reaped).
        Command::new("/bin/sh")
            .args(["-c", "kill -0 \"$1\" 2>/dev/null", "sh", &pid.to_string()])
            .status()
            .unwrap()
            .success()
    }

    fn wait_until(what: &str, mut ok: impl FnMut() -> bool) {
        let t0 = Instant::now();
        while !ok() {
            assert!(t0.elapsed() < Duration::from_secs(20), "waited for {what}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// `sleep 30` in a group of its own, reaped by a thread when it ends.
    fn sleeper() -> (u32, std::thread::JoinHandle<()>) {
        let mut c = Command::new("/bin/sh")
            .args(["-c", "sleep 30 & wait"])
            .process_group(0)
            .spawn()
            .unwrap();
        let id = c.id();
        (id, std::thread::spawn(move || drop(c.wait())))
    }

    /// The script under every shell at hand: dash is `/bin/sh` on Debian and Ubuntu, bash on
    /// macOS.
    #[test]
    fn the_keeper_kills_listed_groups_and_removes_listed_paths_at_end_of_input() {
        let shells: Vec<&str> = ["/bin/sh", "/bin/dash", "/bin/bash"]
            .into_iter()
            .filter(|s| Path::new(s).exists())
            .collect();
        for sh in shells {
            let base = std::env::temp_dir().join(format!(
                "cinecut-keeper-{}-{}",
                std::process::id(),
                sh.rsplit('/').next().unwrap()
            ));
            let _ = std::fs::remove_dir_all(&base);
            let odd = base.join("a b*c 'd\" $e");
            let gone = base.join("parts");
            let kept = base.join("kept");
            let other = base.join("other");
            for d in [&odd, &gone, &kept] {
                std::fs::create_dir_all(d.join("inner")).unwrap();
                std::fs::write(d.join("inner/f"), b"x").unwrap();
            }
            std::fs::create_dir_all(&other).unwrap();
            let file = base.join(".out.mp4.1-2.part.mp4");
            std::fs::write(&file, b"x").unwrap();
            let (listed, w1) = sleeper();
            let (struck, w2) = sleeper();
            let (twice, w3) = sleeper();
            let mut k = Command::new(sh)
                .args(["-c", SCRIPT, "cinecut-keeper"])
                .stdin(Stdio::piped())
                .spawn()
                .unwrap();
            let mut input = k.stdin.take().unwrap();
            let mut say = |l: &str| input.write_all(l.as_bytes()).unwrap();
            say(&format!(
                "+g{listed}\n+g{struck}\n+g{twice}\n+g{twice}\n-g{twice}\n"
            ));
            say(&format!("-g{struck}\n-g99999999\n"));
            // Hostile or broken lines change nothing.
            say("+g0\n+g1\n+g-5\n+gabc\n+g\n-g\n+d\n+drelative\n-d/nowhere\nnoise\n\n");
            say(&format!("+d{}\n+d{}\n", odd.display(), gone.display()));
            say(&format!("+d{}\n", file.display()));
            say(&format!("+d{}\n-d{}\n", kept.display(), kept.display()));
            say(&format!("+d{}\n", other.join("missing").display()));
            assert!(alive(listed) && alive(struck));
            drop(input);
            let t0 = Instant::now();
            assert!(k.wait().unwrap().success(), "{sh}");
            assert!(
                t0.elapsed() < Duration::from_secs(5),
                "{sh}: {:?}",
                t0.elapsed()
            );
            wait_until("the listed groups to end", || {
                !alive(listed) && !alive(twice)
            });
            w1.join().unwrap();
            w3.join().unwrap();
            assert!(alive(struck), "{sh}: a group struck off stays");
            assert!(!odd.exists() && !gone.exists(), "{sh}: listed folders go");
            assert!(!file.exists(), "{sh}: a listed file goes");
            assert!(
                kept.join("inner/f").exists(),
                "{sh}: a folder struck off stays"
            );
            assert!(other.exists(), "{sh}");
            let _ = Command::new("/bin/sh")
                .args(["-c", "kill -s KILL -- \"-$1\"", "sh", &struck.to_string()])
                .status();
            w2.join().unwrap();
            std::fs::remove_dir_all(&base).unwrap();
        }
    }
}
