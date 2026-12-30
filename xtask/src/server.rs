use std::{net::TcpListener, path::Path, process::Stdio, time::Duration};

use tokio::{
    process::{Child, Command},
    time::timeout,
};
#[cfg(windows)]
use windows_sys::Win32::System::{
    Console::{CTRL_BREAK_EVENT, GenerateConsoleCtrlEvent},
    Threading::CREATE_NEW_PROCESS_GROUP,
};

use crate::Result;

// 同じコンソールに残したまま、Ctrl+Break は今回起動したグループにだけ送る。
pub async fn run(
    dir: &Path,
    config: Option<&Path>,
    port: u16,
    limit: Duration,
    stderr: Stdio,
    check: impl AsyncFnOnce(&str, u32) -> Result<()>,
) -> Result<()> {
    let mut cmd = Command::new(dir.join(crate::package::EXE));
    cmd.current_dir(dir).stderr(stderr).kill_on_drop(true);
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NEW_PROCESS_GROUP);
    if let Some(file) = config {
        cmd.arg("--config").arg(file);
    }
    // 使用中の既定ポートに対して検査を始めない。
    drop(
        TcpListener::bind(("127.0.0.1", port))
            .map_err(|e| format!("ポート {port} を使用できません: {e}"))?,
    );
    let mut child = cmd.spawn()?;
    let pid = child.id().ok_or("IOTA の PID がありません")?;
    let base = format!("http://127.0.0.1:{port}");
    let result = tokio::select! {
        status = child.wait() => return Err(format!("検査中に IOTA が終了しました: {}", status?).into()),
        result = timeout(limit, check(&base, pid)) => result,
    };
    let shutdown = stop(&mut child).await;
    if shutdown.is_err() && child.try_wait()?.is_none() {
        // kill_on_drop は保険。失敗時にも一時ディレクトリを破棄する前に回収する。
        child.kill().await?;
    }
    shutdown?;
    result.map_err(|_| "IOTA の検査がタイムアウトしました")?
}

async fn stop(child: &mut Child) -> Result<()> {
    let pid = child.id().ok_or("IOTA は既に終了しています")?;
    #[cfg(target_os = "linux")]
    {
        use rustix::process::{Pid, Signal, kill_process};
        kill_process(
            Pid::from_raw(pid.try_into()?).ok_or("PID が不正です")?,
            Signal::TERM,
        )?;
    }
    #[cfg(windows)]
    // SAFETY: CREATE_NEW_PROCESS_GROUP で起動した子の ID を使用する。
    if unsafe { GenerateConsoleCtrlEvent(CTRL_BREAK_EVENT, pid) } == 0 {
        return Err(format!("Ctrl+Break の送信失敗: {}", std::io::Error::last_os_error()).into());
    }
    let exit = timeout(Duration::from_secs(15), child.wait())
        .await
        .map_err(|_| "IOTA が終了期限を超過しました")??;
    if !exit.success() {
        return Err(format!("IOTA の異常終了: {exit}").into());
    }
    Ok(())
}
