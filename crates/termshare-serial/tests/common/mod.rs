use rustix::{
    event::{PollFd, PollFlags, Timespec, poll},
    pty::{self, OpenptFlags},
};
use std::{fs::File, io::Read};

pub fn pair() -> (File, String) {
    let fd = pty::openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY | OpenptFlags::CLOEXEC).unwrap();
    pty::grantpt(&fd).unwrap();
    pty::unlockpt(&fd).unwrap();
    let path = pty::ptsname(&fd, vec![]).unwrap().into_string().unwrap();
    (File::from(fd), path)
}

pub fn expect(file: &mut File, mut bytes: &[u8]) {
    let timeout = Timespec {
        tv_sec: 5,
        tv_nsec: 0,
    };
    while !bytes.is_empty() {
        let mut fds = [PollFd::new(file, PollFlags::IN)];
        assert_eq!(
            poll(&mut fds, Some(&timeout)).unwrap(),
            1,
            "waiting for {bytes:?}"
        );
        let mut buf = [0; 256];
        let n = file.read(&mut buf).unwrap();
        assert_ne!(n, 0);
        assert!(
            bytes.starts_with(&buf[..n]),
            "got {:?}, expected {bytes:?}",
            &buf[..n]
        );
        bytes = &bytes[n..];
    }
}
