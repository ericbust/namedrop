#![allow(dead_code)]

use std::{
    fs,
    io::{BufRead, BufReader},
    os::unix::process::CommandExt,
    path::Path,
    process::{Child, Command, Stdio},
};

pub struct Process(Child);

impl Process {
    pub fn pid(&self) -> u32 {
        self.0.id()
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

pub fn process(
    root: &Path,
    args: &[&str],
    enabled: bool,
    command: impl FnOnce(&Path) -> Command,
) -> Process {
    fs::create_dir_all(root).unwrap();
    let source = root.join("process.c");
    let program = root.join("process-fixture");
    fs::write(&source, "#include <unistd.h>\n#include <stdio.h>\nint main(void) { puts(\"ready\"); fflush(stdout); sleep(60); return 0; }\n").unwrap();
    assert!(
        Command::new("cc")
            .arg(&source)
            .arg("-o")
            .arg(&program)
            .status()
            .unwrap()
            .success()
    );
    let mut command = command(&program);
    command
        .arg0("agy")
        .process_group(0)
        .args(args)
        .env_remove("AGY_ENABLE_SHARED_SERVER");
    if enabled {
        command.env("AGY_ENABLE_SHARED_SERVER", "1");
    }
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut ready = String::new();
    BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut ready)
        .unwrap();
    assert_eq!(ready, "ready\n");
    Process(child)
}
