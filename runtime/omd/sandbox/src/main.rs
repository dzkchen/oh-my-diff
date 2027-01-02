#[cfg(target_os = "linux")]
fn main() {
    let mut args = std::env::args().skip(1);
    let fail = |message: String| -> ! {
        eprintln!("omd-sandbox: {message}");
        std::process::exit(126)
    };
    if std::env::args().nth(1).as_deref() == Some("--status") {
        println!("{}", codex_omd_sandbox::summary());
        return;
    }
    if args.next().as_deref() != Some("--policy") {
        fail("usage: omd-sandbox --policy JSON -- PROGRAM [ARGS...]".into());
    }
    let policy: codex_omd_sandbox::Policy =
        match args.next().map(|text| serde_json::from_str(&text)) {
            Some(Ok(policy)) => policy,
            Some(Err(error)) => fail(format!("sandbox_policy_invalid: {error}")),
            None => fail("sandbox_policy_invalid: missing policy".into()),
        };
    if args.next().as_deref() != Some("--") {
        fail("usage: omd-sandbox --policy JSON -- PROGRAM [ARGS...]".into());
    }
    let Some(program) = args.next() else {
        fail("exec_command_empty".into());
    };
    let args: Vec<String> = args.collect();
    if policy.container_boundary {
        match codex_omd_sandbox::enforce(&policy) {
            Ok(enforced) => codex_omd_sandbox::exec(&program, &args, &enforced.layers),
            Err(error) => fail(error),
        }
    }
    let placeholders = codex_omd_sandbox::prepare(&policy).unwrap_or_else(|error| fail(error));
    let isolate = codex_omd_sandbox::isolation_available(&policy);
    if isolate || codex_omd_sandbox::needs_supervisor(&policy) || !placeholders.is_empty() {
        codex_omd_sandbox::supervise(&policy, &program, &args, placeholders, isolate);
    }
    match codex_omd_sandbox::enforce(&policy) {
        Ok(enforced) => codex_omd_sandbox::exec(&program, &args, &enforced.layers),
        Err(error) => fail(error),
    }
}

#[cfg(windows)]
mod container;
#[cfg(windows)]
mod desktop;
#[cfg(windows)]
mod downloads;
#[cfg(windows)]
mod stage;

#[cfg(windows)]
fn main() {
    std::process::exit(container::run());
}

#[cfg(not(any(target_os = "linux", windows)))]
fn main() {
    eprintln!("omd-sandbox: sandbox_unavailable: Landlock sandboxes exist only on Linux");
    std::process::exit(126);
}
