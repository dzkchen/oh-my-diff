use libc::sock_filter;

const LD_W_ABS: u16 = 0x20;
const JEQ_K: u16 = 0x15;
#[cfg(target_arch = "x86_64")]
const JGE_K: u16 = 0x35;
const AND_K: u16 = 0x54;
const RET_K: u16 = 0x06;

const RET_KILL_PROCESS: u32 = 0x8000_0000;
const RET_ERRNO: u32 = 0x0005_0000;
pub(crate) const RET_ALLOW: u32 = 0x7fff_0000;

const OFFSET_NR: u32 = 0;
const OFFSET_ARCH: u32 = 4;
const fn offset_arg(index: u32) -> u32 {
    16 + index * 8
}

#[cfg(target_arch = "x86_64")]
const ARCH: u32 = 0xc000_003e;
#[cfg(target_arch = "aarch64")]
const ARCH: u32 = 0xc000_00b7;

pub(crate) const fn errno(code: i32) -> u32 {
    RET_ERRNO | (code as u32 & 0xffff)
}

#[derive(Clone, Copy)]
pub(crate) enum Test {
    Eq(u32, u32),
    Ne(u32, u32),
    MaskedEq(u32, u32, u32),
    MaskedNe(u32, u32, u32),
}

pub(crate) struct Rule {
    pub nr: i64,
    pub tests: Vec<Test>,
    pub action: u32,
}

impl Rule {
    pub(crate) fn always(nr: i64, action: u32) -> Self {
        Self {
            nr,
            tests: Vec::new(),
            action,
        }
    }
}

fn statement(code: u16, k: u32) -> sock_filter {
    sock_filter {
        code,
        jt: 0,
        jf: 0,
        k,
    }
}

fn jump(code: u16, k: u32, jt: u8, jf: u8) -> sock_filter {
    sock_filter { code, jt, jf, k }
}

pub(crate) fn program(rules: &[Rule]) -> Vec<sock_filter> {
    let mut program = vec![
        statement(LD_W_ABS, OFFSET_ARCH),
        jump(JEQ_K, ARCH, 1, 0),
        statement(RET_K, RET_KILL_PROCESS),
        statement(LD_W_ABS, OFFSET_NR),
    ];
    #[cfg(target_arch = "x86_64")]
    program.extend([
        jump(JGE_K, 0x4000_0000, 0, 1),
        statement(RET_K, errno(libc::ENOSYS)),
    ]);
    for rule in rules {
        let mut body: Vec<(sock_filter, bool)> = Vec::new();
        for test in &rule.tests {
            match *test {
                Test::Eq(arg, value) | Test::Ne(arg, value) => {
                    body.push((statement(LD_W_ABS, offset_arg(arg)), false));
                    body.push((jump(JEQ_K, value, 0, 0), matches!(test, Test::Eq(..))));
                }
                Test::MaskedEq(arg, mask, value) | Test::MaskedNe(arg, mask, value) => {
                    body.push((statement(LD_W_ABS, offset_arg(arg)), false));
                    body.push((statement(AND_K, mask), false));
                    body.push((jump(JEQ_K, value, 0, 0), matches!(test, Test::MaskedEq(..))));
                }
            }
        }
        let length = body.len() + 2;
        program.push(jump(JEQ_K, rule.nr as u32, 0, (length - 1) as u8));
        for (index, (mut instruction, equal)) in body.into_iter().enumerate() {
            if instruction.code == JEQ_K {
                let skip = (length - 1 - index - 1) as u8;
                if equal {
                    instruction.jf = skip;
                } else {
                    instruction.jt = skip;
                }
            }
            program.push(instruction);
        }
        program.push(statement(RET_K, rule.action));
        program.push(statement(LD_W_ABS, OFFSET_NR));
    }
    program.push(statement(RET_K, RET_ALLOW));
    program
}

pub(crate) fn load(program: &[sock_filter], flags: libc::c_ulong) -> std::io::Result<i32> {
    let fprog = libc::sock_fprog {
        len: program.len() as u16,
        filter: program.as_ptr() as *mut sock_filter,
    };
    let result = unsafe {
        libc::syscall(
            libc::SYS_seccomp,
            libc::SECCOMP_SET_MODE_FILTER,
            flags,
            &fprog as *const libc::sock_fprog,
        )
    };
    if result < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(result as i32)
}

pub(crate) fn user_notification_available() -> bool {
    let action: u32 = 0x7fc0_0000;
    unsafe {
        libc::syscall(
            libc::SYS_seccomp,
            libc::SECCOMP_GET_ACTION_AVAIL,
            0,
            &action as *const u32,
        ) == 0
    }
}
