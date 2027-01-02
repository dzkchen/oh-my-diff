//! Removes the empty jobs that refused background downloads leave in the user's download queue, which holds 60.

use windows::Win32::Networking::BackgroundIntelligentTransferService::BG_JOB_PROGRESS;
use windows::Win32::Networking::BackgroundIntelligentTransferService::BackgroundCopyManager;
use windows::Win32::Networking::BackgroundIntelligentTransferService::IBackgroundCopyJob4;
use windows::Win32::Networking::BackgroundIntelligentTransferService::IBackgroundCopyManager;
use windows::Win32::System::Com::CLSCTX_LOCAL_SERVER;
use windows::Win32::System::Com::COINIT_MULTITHREADED;
use windows::Win32::System::Com::CoCreateInstance;
use windows::Win32::System::Com::CoInitializeEx;
use windows::Win32::System::Com::CoInitializeSecurity;
use windows::Win32::System::Com::EOAC_NONE;
use windows::Win32::System::Com::RPC_C_AUTHN_LEVEL_DEFAULT;
use windows::Win32::System::Com::RPC_C_IMP_LEVEL_IMPERSONATE;
use windows::Win32::System::Services::OpenSCManagerW;
use windows::Win32::System::Services::OpenServiceW;
use windows::Win32::System::Services::QueryServiceStatus;
use windows::Win32::System::Services::SC_MANAGER_CONNECT;
use windows::Win32::System::Services::SERVICE_QUERY_STATUS;
use windows::Win32::System::Services::SERVICE_RUNNING;
use windows::Win32::System::Services::SERVICE_STATUS;
use windows::core::Interface;
use windows::core::PCWSTR;
use windows::core::Result;
use windows::core::w;

/// Windows runs sandboxed programs at this integrity level, and the user's own programs above it.
const LOW_INTEGRITY: u32 = 0x1000;

pub(crate) fn clear() -> Result<()> {
    // SAFETY: every pointer is to a local that outlives its call, and this process ends after this.
    unsafe {
        let manager = OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), SC_MANAGER_CONNECT)?;
        let service = OpenServiceW(manager, w!("BITS"), SERVICE_QUERY_STATUS)?;
        let mut status = SERVICE_STATUS::default();
        QueryServiceStatus(service, &mut status)?;
        // Asking a stopped service for its jobs would start it.
        if status.dwCurrentState != SERVICE_RUNNING {
            return Ok(());
        }
        CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
        CoInitializeSecurity(
            None,
            -1,
            None,
            None,
            RPC_C_AUTHN_LEVEL_DEFAULT,
            RPC_C_IMP_LEVEL_IMPERSONATE,
            None,
            EOAC_NONE,
            None,
        )?;
        let manager: IBackgroundCopyManager =
            CoCreateInstance(&BackgroundCopyManager, None, CLSCTX_LOCAL_SERVER)?;
        let jobs = manager.EnumJobs(0)?;
        let mut found = vec![None; jobs.GetCount()? as usize];
        let mut count = 0;
        jobs.Next(&mut found, &mut count)?;
        for job in found.into_iter().flatten() {
            let mut progress = BG_JOB_PROGRESS::default();
            if job.GetProgress(&mut progress).is_ok()
                && progress.FilesTotal == 0
                && job
                    .cast::<IBackgroundCopyJob4>()
                    .and_then(|job| job.GetOwnerIntegrityLevel())
                    .is_ok_and(|level| level <= LOW_INTEGRITY)
            {
                let _ = job.Cancel();
            }
        }
    }
    Ok(())
}
