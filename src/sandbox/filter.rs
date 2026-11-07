//! The system calls that programs in a sandbox cannot use.
//!
//! A sandbox has a network of its own, but some kinds of sockets do not belong to a
//! network. AF_VSOCK, for example, leads to the virtual machines of this computer,
//! past the proxy. So only the kinds are left that stay inside. Keys do not belong to
//! a sandbox either: a program could read those of the operator, or leave some for
//! the next one. And no program gets a lease on a file: whoever wants to open or remove
//! that file then waits, and with the files in `/run/files` that is the app itself. With
//! userfaultfd, a program could keep such a folder busy for as long as it wants.
//!
//! This is a program for the kernel, which runs it at each system call. Bubblewrap
//! sets it for everything in the sandbox, and nothing there can take it away.

use std::io::{self, PipeReader, Write};
use std::mem::offset_of;

use anyhow::{Context, ensure};
use libc::{c_int, c_long, seccomp_data, sock_filter};

/// The kind of computer that the numbers of the system calls below are for, as the
/// kernel names it. Without one, there is no filter and no sandbox.
#[cfg(target_arch = "x86_64")]
const MACHINE: Option<u16> = Some(libc::EM_X86_64);
#[cfg(all(target_arch = "aarch64", target_endian = "little"))]
const MACHINE: Option<u16> = Some(libc::EM_AARCH64);
#[cfg(not(any(
    target_arch = "x86_64",
    all(target_arch = "aarch64", target_endian = "little")
)))]
const MACHINE: Option<u16> = None;
/// Added to the machine: 64 bits, and the lowest byte of a number first.
const AUDIT_ARCH: u32 = 0x8000_0000 | 0x4000_0000;
/// On x86_64, the numbers from here on are those calls once more, for programs with
/// short addresses. Other machines have none that are as high.
const X32: u32 = 0x4000_0000;

const FAMILIES: &[c_int] = &[
    libc::AF_UNIX,
    libc::AF_INET,
    libc::AF_INET6,
    libc::AF_NETLINK,
];
/// Refused as if this kernel did not have them. io_uring makes sockets without the
/// calls that are looked at here.
const CLOSED: &[c_long] = &[
    libc::SYS_io_uring_setup,
    libc::SYS_io_uring_enter,
    libc::SYS_io_uring_register,
    libc::SYS_keyctl,
    libc::SYS_add_key,
    libc::SYS_request_key,
    libc::SYS_userfaultfd,
];

/// What is refused of `fcntl`, as if the disk did not have it. Both work for a file that is
/// open only for reading.
const LEASES: &[c_int] = &[libc::F_SETLEASE, F_SETDELEG];
/// Newer than `libc`. It also works for folders.
const F_SETDELEG: c_int = 1040;

/// The filter for the option `--seccomp` of Bubblewrap, to be read once.
pub(super) fn open() -> anyhow::Result<PipeReader> {
    let machine = MACHINE.context("sandboxes work only on x86_64 and aarch64")?;
    let (reader, mut writer) = io::pipe()?;
    for step in program(machine) {
        writer.write_all(&step.code.to_ne_bytes())?;
        writer.write_all(&[step.jt, step.jf])?;
        writer.write_all(&step.k.to_ne_bytes())?;
    }
    Ok(reader)
}

/// Makes sure that the filter holds for this process, and with it for everything
/// that it starts.
pub(super) fn check() -> anyhow::Result<()> {
    // SAFETY: takes no pointers.
    let mode = unsafe { libc::prctl(libc::PR_GET_SECCOMP) };
    // Without the filter, this has a wrong argument.
    // SAFETY: takes no pointers.
    let answer = unsafe { libc::syscall(libc::SYS_keyctl, -1 as c_long) };
    let error = (answer == -1).then(io::Error::last_os_error);
    ensure!(
        is_in_force(mode, error.and_then(|error| error.raw_os_error())),
        "the system calls of the sandbox are not filtered"
    );
    Ok(())
}

/// Whether the filter is there, from the mode of the process and the error of
/// `keyctl`. Neither is enough alone: a container has a filter of its own, which
/// answers in another way, and a kernel without keys has the same answer without any
/// filter.
fn is_in_force(mode: c_int, error: Option<i32>) -> bool {
    mode == libc::SECCOMP_MODE_FILTER.cast_signed() && error == Some(libc::ENOSYS)
}

fn program(machine: u16) -> Vec<sock_filter> {
    let refused = |error: c_int| end(libc::SECCOMP_RET_ERRNO | error.cast_unsigned());
    let mut program = vec![
        load(offset_of!(seccomp_data, arch)),
        skip_if(libc::BPF_JEQ, AUDIT_ARCH | u32::from(machine), 1, 0),
        // Of a 32-bit program, which has other numbers. An error would not do: it
        // could not even end itself then.
        end(libc::SECCOMP_RET_KILL_PROCESS),
        load(offset_of!(seccomp_data, nr)),
        skip_if(libc::BPF_JGE, X32, 0, 1),
        refused(libc::ENOSYS),
    ];
    for call in CLOSED {
        program.push(skip_if(libc::BPF_JEQ, number(*call), 0, 1));
        program.push(refused(libc::ENOSYS));
    }
    let mut about_fcntl = vec![
        // Its command. The kernel does not look at the upper half.
        load(offset_of!(seccomp_data, args) + 8),
    ];
    for command in LEASES {
        about_fcntl.push(skip_if(libc::BPF_JEQ, command.cast_unsigned(), 0, 1));
        about_fcntl.push(refused(libc::EINVAL));
    }
    about_fcntl.push(end(libc::SECCOMP_RET_ALLOW));
    let steps = about_fcntl.len() as u8;
    // For any other call, its number is still loaded after that.
    program.push(skip_if(libc::BPF_JEQ, number(libc::SYS_fcntl), 0, steps));
    program.append(&mut about_fcntl);
    program.extend([
        skip_if(libc::BPF_JEQ, number(libc::SYS_socket), 2, 0),
        skip_if(libc::BPF_JEQ, number(libc::SYS_socketpair), 1, 0),
        end(libc::SECCOMP_RET_ALLOW),
        // The lower half of the first argument. The kernel does not look at the rest.
        load(offset_of!(seccomp_data, args)),
    ]);
    for family in FAMILIES {
        program.push(skip_if(libc::BPF_JEQ, family.cast_unsigned(), 0, 1));
        program.push(end(libc::SECCOMP_RET_ALLOW));
    }
    program.push(refused(libc::EAFNOSUPPORT));
    program
}

/// All of them are small numbers.
fn number(call: c_long) -> u32 {
    call as u32
}

/// Takes four bytes of what the kernel knows about the call.
fn load(offset: usize) -> sock_filter {
    step(libc::BPF_LD | libc::BPF_W | libc::BPF_ABS, offset as u32)
}

/// Compares what was loaded, and leaves out so many of the next steps.
fn skip_if(comparison: u32, value: u32, if_so: u8, if_not: u8) -> sock_filter {
    sock_filter {
        jt: if_so,
        jf: if_not,
        ..step(libc::BPF_JMP | libc::BPF_K | comparison, value)
    }
}

fn end(answer: u32) -> sock_filter {
    step(libc::BPF_RET | libc::BPF_K, answer)
}

fn step(code: u32, k: u32) -> sock_filter {
    sock_filter {
        // All codes are below 256.
        code: code as u16,
        jt: 0,
        jf: 0,
        k,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What the kernel does with a call: the machine, its number and the first two
    /// arguments.
    fn answer(program: &[sock_filter], machine: u32, call: u32, arguments: [u64; 2]) -> u32 {
        let mut data = [0; size_of::<seccomp_data>()];
        let mut put = |offset: usize, bytes: &[u8]| {
            data[offset..offset + bytes.len()].copy_from_slice(bytes);
        };
        put(offset_of!(seccomp_data, nr), &call.to_le_bytes());
        put(offset_of!(seccomp_data, arch), &machine.to_le_bytes());
        for (place, argument) in arguments.iter().enumerate() {
            let offset = offset_of!(seccomp_data, args) + 8 * place;
            put(offset, &argument.to_le_bytes());
        }
        let (mut at, mut loaded) = (0, 0);
        loop {
            let step = program[at];
            let (skip_if_so, skip_if_not) = (usize::from(step.jt), usize::from(step.jf));
            at += 1;
            match u32::from(step.code) {
                0x20 => {
                    let place = step.k as usize;
                    loaded = u32::from_le_bytes(data[place..place + 4].try_into().unwrap());
                }
                0x15 if loaded == step.k => at += skip_if_so,
                0x35 if loaded >= step.k => at += skip_if_so,
                0x15 | 0x35 => at += skip_if_not,
                0x06 => return step.k,
                code => panic!("no such step: {code:#x}"),
            }
        }
    }

    #[test]
    fn neither_a_container_nor_an_old_kernel_passes_for_the_filter() {
        assert!(is_in_force(2, Some(libc::ENOSYS)));
        for (mode, error) in [
            // No filter, with keys and without.
            (0, Some(libc::EOPNOTSUPP)),
            (0, Some(libc::ENOSYS)),
            // Only that of a container.
            (2, Some(libc::EPERM)),
            (2, Some(libc::EOPNOTSUPP)),
            (2, None),
        ] {
            assert!(!is_in_force(mode, error), "{mode} {error:?}");
        }
    }

    /// Those that a program can try on this computer are tested from inside a
    /// sandbox. This is for the others.
    #[test]
    fn each_call_gets_its_answer() {
        const ALLOW: u32 = 0x7fff_0000;
        const KILL: u32 = 0x8000_0000;
        let refused = |error: c_int| 0x0005_0000 | error as u32;
        for (machine, name) in [
            (libc::EM_X86_64, 0xc000_003e),
            (libc::EM_AARCH64, 0xc000_00b7),
        ] {
            let program = program(machine);
            let answer_to =
                |call: c_long, first, second| answer(&program, name, call as u32, [first, second]);
            let answer = |call: c_long, argument| answer_to(call, argument, 0);
            for call in [0, 1, libc::SYS_connect, libc::SYS_execve, 500, 0x3fff_ffff] {
                assert_eq!(answer(call, 40), ALLOW, "{call}");
            }
            for call in CLOSED {
                assert_eq!(answer(*call, 0), refused(libc::ENOSYS), "{call}");
            }
            for call in [libc::SYS_socket, libc::SYS_socketpair] {
                for family in 0..100 {
                    let expected = match family {
                        1 | 2 | 10 | 16 => ALLOW,
                        _ => refused(libc::EAFNOSUPPORT),
                    };
                    assert_eq!(answer(call, family), expected, "{call} {family}");
                    assert_eq!(answer(call, 1 << 32 | family), expected, "{call} {family}");
                }
                // The same call with the bit of x32.
                assert_eq!(answer(call | 1 << 30, 1), refused(libc::ENOSYS));
            }
            // The other commands of this call, such as those for locks and flags, stay.
            for command in 0..2000 {
                let expected = match command {
                    1024 | 1040 => refused(libc::EINVAL),
                    _ => ALLOW,
                };
                for first in [0, 1024, 1040] {
                    let more = 1 << 32 | command;
                    assert_eq!(answer_to(libc::SYS_fcntl, first, command), expected);
                    assert_eq!(answer_to(libc::SYS_fcntl, first, more), expected);
                }
            }
            // In another call, these numbers mean something else.
            for call in [libc::SYS_read, libc::SYS_ioctl, libc::SYS_connect] {
                assert_eq!(answer_to(call, 0, 1024), ALLOW);
            }
            assert_eq!(answer(-1, 1), refused(libc::ENOSYS));
        }
        // A 32-bit program on each of them, and each of them on the other.
        let program = program(libc::EM_X86_64);
        for other in [0x4000_0003, 0x4000_0028, 0xc000_00b7] {
            assert_eq!(answer(&program, other, 1, [0, 0]), KILL);
        }
    }
}
