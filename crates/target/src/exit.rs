use proc::{Child, Exit};
use std::time::Duration;
const POLL: Duration = Duration::from_millis(10);
pub(crate) async fn exit_of(child: &Child) -> Exit {
    #[cfg(target_os = "linux")]
    {
        if let Ok(fd) = child.pidfd().try_clone_to_owned()
            && let Ok(fd) = crate::pidfd::register(fd)
        {
            loop {
                if let Ok(Some(exit)) = child.try_wait() {
                    return exit;
                }
                match fd.readable().await {
                    Ok(mut ready) => ready.clear_ready(),
                    Err(_) => break,
                }
            }
        }
        poll_exit(child, POLL).await
    }
    #[cfg(not(target_os = "linux"))]
    {
        poll_exit(child, POLL).await
    }
}
async fn poll_exit(child: &Child, every: Duration) -> Exit {
    loop {
        if let Ok(Some(exit)) = child.try_wait() {
            return exit;
        }
        tokio::time::sleep(every).await;
    }
}
