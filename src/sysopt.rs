//! Otimizações automáticas de memória do sistema durante o uso do Livecore.
//!
//! O Rygel (servidor DLNA/UPnP do GNOME) é ativado por D-Bus e indexa todos
//! os discos montados; em máquinas com bibliotecas grandes ele pode ocupar
//! vários GB (e spawnar dezenas de `mx-extract`) e levar o sistema ao OOM
//! killer, que acaba por encerrar o jogo em execução.
//!
//! Enquanto o Livecore está aberto (e sempre que uma live/gravação vai
//! começar), o serviço é suspenso temporariamente:
//!   1. `systemctl --user mask --runtime rygel.service` impede que o D-Bus o
//!      reative;
//!   2. `stop --no-block` pede uma paragem limpa; se o Rygel não sair em ~2 s
//!      (ele costuma ficar preso a indexar), SIGKILL no cgroup do serviço
//!      liberta a RAM imediatamente;
//!   3. ao fechar o Livecore, a máscara temporária é removida e o serviço é
//!      reiniciado se estava ativo antes.
//!
//! A máscara é `--runtime` (fica em `/run/user/<uid>/...`), pelo que um
//! encerramento abrupto do Livecore não deixa alterações permanentes: ela
//! desaparece no logout/reboot. Para desativar este comportamento, defina
//! `LIVECORE_KEEP_RYGEL=1` no ambiente.
//!
//! Isto não afeta o Livecore, o GNOME Shell nem o sistema: o Rygel é apenas
//! um servidor opcional de compartilhamento de mídia em rede (DLNA/UPnP).
//! Se você não transmite mídia para uma TV/console, ninguém depende dele.

use std::process::{Command, ExitStatus, Stdio};
use std::sync::{Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

const UNIT: &str = "rygel.service";
const OPT_OUT_ENV: &str = "LIVECORE_KEEP_RYGEL";
/// Tempo de cortesia para o Rygel encerrar sozinho antes do SIGKILL.
const GRACEFUL_STOP: Duration = Duration::from_millis(2000);
/// Tempo máximo de espera após o SIGKILL para o cgroup esvaziar.
const KILL_WAIT: Duration = Duration::from_millis(1500);

#[derive(Default)]
struct State {
    evaluated: bool,
    was_active: bool,
    masked_by_us: bool,
    restored: bool,
}

static STATE: OnceLock<Mutex<State>> = OnceLock::new();

fn state() -> &'static Mutex<State> {
    STATE.get_or_init(|| Mutex::new(State::default()))
}

fn opted_out() -> bool {
    std::env::var_os(OPT_OUT_ENV).is_some()
}

fn systemctl(args: &[&str]) -> Option<ExitStatus> {
    Command::new("systemctl")
        .arg("--user")
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .ok()
}

fn is_active_checked() -> Option<bool> {
    systemctl(&["is-active", "--quiet", UNIT]).map(|s| s.success())
}

fn is_active() -> bool {
    is_active_checked().unwrap_or(false)
}

fn enabled_state() -> String {
    Command::new("systemctl")
        .arg("--user")
        .args(["is-enabled", UNIT])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default()
}

fn is_masked(state: &str) -> bool {
    state == "masked" || state == "masked-runtime"
}

/// Suspende o Rygel se estiver ativo e o mantém mascarado (em runtime)
/// enquanto o Livecore estiver em execução. Corre numa thread de fundo.
fn pause_rygel_locked() -> Result<(), String> {
    let mut g = state()
        .lock()
        .map_err(|_| "estado da otimização indisponível".to_string())?;
    if g.restored {
        return Ok(());
    }
    // Sem systemd de utilizador (ou systemctl ausente): não há o que fazer.
    let Some(active_now) = is_active_checked() else {
        return Ok(());
    };
    if !g.evaluated {
        let en = enabled_state();
        if !is_masked(&en)
            && systemctl(&["mask", "--runtime", UNIT]).map_or(false, |s| s.success())
        {
            g.masked_by_us = true;
        }
        g.evaluated = true;
    }
    if !active_now {
        return Ok(());
    }
    g.was_active = true;
    // Pede a paragem pelo systemd (que envia SIGTERM ao processo principal).
    // Não esperamos os 90 s de TimeoutStopUSec: o Rygel muitas vezes está
    // preso a indexar e continua a ocupar GB de RAM.
    let _ = systemctl(&["stop", "--no-block", UNIT]);
    let deadline = Instant::now() + GRACEFUL_STOP;
    while Instant::now() < deadline {
        if !is_active() {
            return Ok(());
        }
        thread::sleep(Duration::from_millis(100));
    }
    if is_active() {
        // A máscara já foi aplicada acima, portanto o `Restart=on-failure` do
        // unit não consegue reativá-lo.
        let _ = systemctl(&["kill", "--signal=SIGKILL", "--kill-whom=all", UNIT]);
        let deadline = Instant::now() + KILL_WAIT;
        while Instant::now() < deadline && is_active() {
            thread::sleep(Duration::from_millis(50));
        }
        // Conclui o job de paragem e limpa qualquer estado "failed".
        let _ = systemctl(&["stop", UNIT]);
    }
    Ok(())
}

/// Agenda a suspensão do Rygel em segundo plano (não bloqueia a UI).
/// Chamado ao iniciar o app e novamente antes de iniciar live/gravação.
pub fn pause_rygel_async() {
    if opted_out() {
        return;
    }
    let _ = thread::Builder::new()
        .name("lc-rygel-pause".into())
        .spawn(|| {
            if let Err(e) = pause_rygel_locked() {
                eprintln!("[sysopt] {}", e);
            }
        });
}

/// Remove a máscara temporária e reinicia o Rygel se ele estava ativo antes
/// de o Livecore o ter suspenso. Deve ser chamado ao encerrar o app; a parte
/// demorada (arranque do serviço) corre sem bloquear o fecho.
pub fn restore_rygel_on_exit() {
    let Ok(mut g) = state().lock() else {
        return;
    };
    if g.restored || !g.evaluated {
        return;
    }
    g.restored = true;
    let masked = g.masked_by_us;
    let should_start = g.was_active;
    g.masked_by_us = false;
    drop(g);
    if masked {
        let _ = systemctl(&["unmask", "--runtime", UNIT]);
    }
    if should_start {
        let _ = Command::new("systemctl")
            .arg("--user")
            .args(["start", "--no-block", UNIT])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_persistent_and_runtime_masks() {
        assert!(is_masked("masked"));
        assert!(is_masked("masked-runtime"));
        assert!(!is_masked("disabled"));
        assert!(!is_masked("enabled"));
        assert!(!is_masked(""));
    }
}
