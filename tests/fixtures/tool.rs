//! Minimal adb process backed by an isolated directory.
use std::{
    env, fs,
    io::Write,
    path::{Path, PathBuf},
    process::exit,
};

fn log(line: &str) {
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open("calls")
        .unwrap();
    file.write_all(format!("{line}\n").as_bytes()).unwrap();
}

fn fail(key: &str) {
    if env::var_os(key).is_some() {
        exit(1)
    }
}

fn local(path: &str) -> PathBuf {
    let relative = path.strip_prefix("/data/local/tmp/").unwrap();
    assert!(!relative.contains(".."));
    Path::new("device").join(relative)
}

fn main() {
    let mut args = env::args().skip(1).collect::<Vec<_>>();
    log(&args.join(" "));
    if args[0] == "-s" {
        args.drain(..2);
    }
    match args[0].as_str() {
        "get-state" => fail("FAIL_GET_STATE"),
        "devices" => {
            if env::var_os("DELAY").is_some() {
                println!("private");
                std::thread::sleep(std::time::Duration::from_secs(60));
            }
            fail("FAIL_LIST");
            print!("{}", fs::read_to_string("devices").unwrap());
        }
        "push" => {
            fail("FAIL_PUSH");
            fs::copy(&args[1], local(&args[2])).unwrap();
        }
        "shell" => {
            let cmd = &args[1];
            if cmd.starts_with("if [ -d ") {
                print!(
                    "{}",
                    fs::read_to_string("observation").unwrap_or_else(|_| "absent\n".into())
                );
                return;
            }
            let mut paths = cmd.split('\'').skip(1).step_by(2).map(local);
            match cmd.split_whitespace().next().unwrap() {
                "mkdir" => {
                    fail("FAIL_MKDIR");
                    let dir = paths.next().unwrap();
                    if !dir.ends_with("test.lock.d.guard") && env::var_os("TOKEN_RACE").is_some() {
                        fs::write("owner.token", "other").unwrap();
                    }
                    if fs::create_dir(dir).is_err() {
                        exit(1);
                    }
                }
                "if" => {
                    fail("FAIL_PROBE");
                    println!(
                        "{}",
                        if paths.next().unwrap().exists() {
                            "present"
                        } else {
                            "absent"
                        }
                    );
                }
                "cat" => {
                    fail("FAIL_CAT");
                    match fs::read_to_string(paths.next().unwrap()) {
                        Ok(content) => print!("{content}"),
                        Err(_) => exit(1),
                    }
                }
                "mv" => {
                    fail("FAIL_MV");
                    fs::rename(paths.next().unwrap(), paths.next().unwrap()).unwrap();
                }
                "rm" => {
                    fail("FAIL_REMOTE_RM");
                    fs::remove_dir_all(paths.next().unwrap()).unwrap();
                }
                "rmdir" => {
                    fail("FAIL_GUARD_RMDIR");
                    fs::remove_dir(paths.next().unwrap()).unwrap();
                }
                "sync" => {
                    if env::var_os("BREAK_TOKEN").is_some() {
                        fs::remove_file("owner.token").unwrap();
                        fs::create_dir("owner.token").unwrap();
                    }
                    fail("FAIL_SYNC")
                }
                _ => exit(2),
            }
        }
        _ => exit(2),
    }
}
