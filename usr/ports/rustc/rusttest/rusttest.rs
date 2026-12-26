// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 noxio-dev
//
// rusttest -- the parts of Rust's std that depend on PrismOS, one by one.
// Prints PASS or FAIL per test; the exit status is the number of failures.

use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::{mpsc, Arc, Condvar, Mutex, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use std::{env, panic, thread};

type Outcome = Result<(), Box<dyn std::error::Error>>;

macro_rules! want {
    ($cond:expr) => {
        if !$cond {
            return Err(concat!("line ", line!(), ": ", stringify!($cond)).into());
        }
    };
}

fn scratch(name: &str) -> PathBuf {
    env::temp_dir().join(format!("rusttest-{}-{name}", std::process::id()))
}

fn consts() -> Outcome {
    want!(env::consts::OS == "prismos");
    want!(env::consts::FAMILY == "unix");
    want!(env::args().count() >= 1);
    want!(env::current_exe()?.is_absolute());
    want!(thread::available_parallelism()?.get() >= 1);
    Ok(())
}

fn errors() -> Outcome {
    let e = File::open("/does/not/exist").unwrap_err();
    want!(e.kind() == io::ErrorKind::NotFound);
    want!(!e.to_string().is_empty());
    Ok(())
}

fn files() -> Outcome {
    let path = scratch("file");
    let mut f = OpenOptions::new().read(true).write(true).create_new(true).open(&path)?;
    f.write_all(b"hello, prismos")?;
    f.seek(SeekFrom::Start(7))?;
    let mut s = String::new();
    f.read_to_string(&mut s)?;
    want!(s == "prismos");
    // A second create_new must fail: O_EXCL has mlibc's value.
    let again = OpenOptions::new().write(true).create_new(true).open(&path);
    want!(again.unwrap_err().kind() == io::ErrorKind::AlreadyExists);
    OpenOptions::new().append(true).open(&path)?.write_all(b"!")?;
    let m = fs::metadata(&path)?;
    want!(m.is_file() && m.len() == 15 && m.nlink() == 1);
    fs::set_permissions(&path, fs::Permissions::from_mode(0o640))?;
    want!(fs::metadata(&path)?.permissions().mode() & 0o777 == 0o640);
    let day = UNIX_EPOCH + Duration::from_secs(86_400);
    f.set_times(fs::FileTimes::new().set_modified(day))?;
    want!(fs::metadata(&path)?.modified()? == day);
    f.lock()?;
    f.unlock()?;
    f.set_len(5)?;
    want!(fs::read(&path)? == b"hello");
    fs::remove_file(&path)?;
    want!(!path.exists());
    Ok(())
}

fn directories() -> Outcome {
    let dir = scratch("dir");
    fs::create_dir_all(dir.join("a/b"))?;
    fs::write(dir.join("a/one"), "1")?;
    std::os::unix::fs::symlink("one", dir.join("a/link"))?;
    let mut names: Vec<_> =
        fs::read_dir(dir.join("a"))?.map(|e| e.map(|e| e.file_name())).collect::<Result<_, _>>()?;
    names.sort();
    want!(names == ["b", "link", "one"]);
    want!(fs::symlink_metadata(dir.join("a/link"))?.file_type().is_symlink());
    fs::rename(dir.join("a/one"), dir.join("two"))?;
    want!(fs::read_to_string(dir.join("two"))? == "1");
    fs::remove_dir_all(&dir)?;
    want!(!dir.exists());
    Ok(())
}

fn threads() -> Outcome {
    // Locks sized by the C library: too small, they overwrite each other.
    let locks: Arc<[Mutex<u64>; 8]> = Arc::new(std::array::from_fn(|_| Mutex::new(0)));
    let all: Vec<_> = (0..4)
        .map(|_| {
            let locks = locks.clone();
            thread::spawn(move || {
                for i in 0..4000 {
                    *locks[i % 8].lock().unwrap() += 1;
                }
            })
        })
        .collect();
    for t in all {
        t.join().map_err(|_| "a thread panicked")?;
    }
    want!(locks.iter().all(|l| *l.lock().unwrap() == 2000));

    let shared = Arc::new(RwLock::new(HashMap::new()));
    let (tx, rx) = mpsc::channel();
    for i in 0..4 {
        let (tx, shared) = (tx.clone(), shared.clone());
        thread::spawn(move || {
            shared.write().unwrap().insert(i, i * i);
            tx.send(i).unwrap();
        });
    }
    drop(tx);
    want!(rx.iter().sum::<i32>() == 6);
    want!(shared.read().unwrap()[&3] == 9);
    Ok(())
}

fn waiting() -> Outcome {
    let pair = (Mutex::new(false), Condvar::new());
    let start = Instant::now();
    let (_guard, r) = pair
        .1
        .wait_timeout_while(pair.0.lock().unwrap(), Duration::from_millis(100), |done| !*done)
        .unwrap();
    want!(r.timed_out());
    let waited = start.elapsed();
    want!(waited >= Duration::from_millis(100) && waited < Duration::from_secs(2));
    let start = Instant::now();
    thread::sleep(Duration::from_millis(50));
    want!(start.elapsed() >= Duration::from_millis(50));
    want!(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs() > 1_600_000_000);
    Ok(())
}

fn thread_locals() -> Outcome {
    static DROPPED: Mutex<u32> = Mutex::new(0);
    struct Bye;
    impl Drop for Bye {
        fn drop(&mut self) {
            *DROPPED.lock().unwrap() += 1;
        }
    }
    thread_local!(static X: Bye = const { Bye });
    thread::spawn(|| X.with(|_| ())).join().map_err(|_| "a thread panicked")?;
    want!(*DROPPED.lock().unwrap() == 1);
    Ok(())
}

fn unwinding() -> Outcome {
    let hook = panic::take_hook();
    panic::set_hook(Box::new(|_| ()));
    let r = panic::catch_unwind(|| panic!("caught"));
    panic::set_hook(hook);
    want!(*r.unwrap_err().downcast_ref::<&str>().ok_or("no message")? == "caught");
    Ok(())
}

fn processes() -> Outcome {
    let out = Command::new("/bin/sh").args(["-c", "echo $WORD; exit 3"]).env("WORD", "hi").output()?;
    want!(out.stdout == b"hi\n" && out.status.code() == Some(3));
    let mut cat = Command::new("cat").stdin(Stdio::piped()).stdout(Stdio::piped()).spawn()?;
    cat.stdin.take().ok_or("no stdin")?.write_all(b"through a pipe")?;
    want!(cat.wait_with_output()?.stdout == b"through a pipe");
    want!(Command::new("no-such-program").spawn().unwrap_err().kind() == io::ErrorKind::NotFound);
    Ok(())
}

fn sockets() -> Outcome {
    let (mut a, mut b) = UnixStream::pair()?;
    a.write_all(b"unix")?;
    let mut buf = [0; 4];
    b.read_exact(&mut buf)?;
    want!(&buf == b"unix");
    // Without MSG_NOSIGNAL this kills the program.
    drop(b);
    want!(a.write_all(b"x").unwrap_err().kind() == io::ErrorKind::BrokenPipe);

    let server = TcpListener::bind("127.0.0.1:0")?;
    let addr = server.local_addr()?;
    let client = thread::spawn(move || -> io::Result<()> {
        TcpStream::connect(addr)?.write_all(b"tcp!")
    });
    server.accept()?.0.read_exact(&mut buf)?;
    client.join().map_err(|_| "a thread panicked")??;
    want!(&buf == b"tcp!");
    Ok(())
}

fn main() {
    let tests: [(&str, fn() -> Outcome); 11] = [
        ("constants", consts),
        ("errors", errors),
        ("files", files),
        ("directories", directories),
        ("threads", threads),
        ("waiting", waiting),
        ("thread locals", thread_locals),
        ("unwinding", unwinding),
        ("processes", processes),
        ("sockets", sockets),
        ("hash maps", || {
            let m: HashMap<_, _> = (0..100).map(|i| (i, i.to_string())).collect();
            want!(m[&42] == "42");
            Ok(())
        }),
    ];
    let mut failures = 0;
    for (name, test) in tests {
        match test() {
            Ok(()) => println!("PASS {name}"),
            Err(e) => {
                failures += 1;
                println!("FAIL {name}: {e}");
            }
        }
    }
    println!("rusttest: {} of {} passed", tests.len() - failures, tests.len());
    std::process::exit(failures as i32);
}
