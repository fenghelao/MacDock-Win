use slu_utils::windows::Com;
use windows::Win32::{
    Foundation::{ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND, VARIANT_FALSE, VARIANT_TRUE},
    System::TaskScheduler::{
        IExecAction2, ITaskFolder, ITaskService, TASK_ACTION_EXEC, TASK_CREATE_OR_UPDATE,
        TASK_LOGON_INTERACTIVE_TOKEN, TASK_RUNLEVEL_HIGHEST, TASK_TRIGGER_LOGON, TaskScheduler,
    },
    UI::Shell::FOLDERID_LocalAppData,
};
use windows_core::{BSTR, Interface};

use crate::{error::Result, modules::startup::domain::StartupSystem, windows_api::WindowsApi};

const GROUP_FOLDER: &str = "\\Seelen";
const OLD_APP_TASK_NAME: &str = "Seelen-UI";
const SERVICE_TASK_NAME: &str = "Seelen UI Service";

/// Startup through a Task Scheduler task, so the service runs elevated without a UAC prompt.
pub struct WindowsStartup;

impl WindowsStartup {
    unsafe fn get_task_service() -> Result<ITaskService> {
        unsafe {
            let task_service: ITaskService = Com::create_instance(&TaskScheduler)?;
            task_service.Connect(
                &Default::default(),
                &Default::default(),
                &Default::default(),
                &Default::default(),
            )?;
            Ok(task_service)
        }
    }

    unsafe fn register_task(folder: &ITaskFolder, task_name: &str, task_xml: &BSTR) -> Result<()> {
        unsafe {
            folder.RegisterTask(
                &task_name.into(),
                task_xml,
                TASK_CREATE_OR_UPDATE.0,
                &Default::default(),
                &Default::default(),
                TASK_LOGON_INTERACTIVE_TOKEN,
                &Default::default(),
            )?;
            log::debug!("Registered task {task_name}");
            Ok(())
        }
    }
}

impl StartupSystem for WindowsStartup {
    fn create() -> Self {
        Self
    }

    fn register_service(&self) -> Result<()> {
        let service_path = if WindowsApi::was_installed_using_msix() {
            WindowsApi::known_folder(FOLDERID_LocalAppData)?
                .join("Microsoft\\WindowsApps\\slu-service.exe")
        } else {
            std::env::current_exe()?
        };
        Com::run_with_context(|| unsafe {
            let task_service = Self::get_task_service()?;
            let seelen_folder =
                optional_scheduler_entry(task_service.GetFolder(&GROUP_FOLDER.into()))?;
            let previous_task = match &seelen_folder {
                Some(folder) => {
                    match optional_scheduler_entry(folder.GetTask(&SERVICE_TASK_NAME.into()))? {
                        Some(task) => Some(task),
                        None => {
                            optional_scheduler_entry(folder.GetTask(&OLD_APP_TASK_NAME.into()))?
                        }
                    }
                }
                None => None,
            };
            let root_folder = task_service.GetFolder(&"\\".into())?;

            let task = task_service.NewTask(0)?;
            task.Principal()?.SetRunLevel(TASK_RUNLEVEL_HIGHEST)?;

            let settings = task.Settings()?;
            settings.SetPriority(2)?;
            settings.SetHidden(VARIANT_TRUE)?;
            settings.SetAllowDemandStart(VARIANT_TRUE)?;
            settings.SetDisallowStartIfOnBatteries(VARIANT_FALSE)?;
            settings.SetStopIfGoingOnBatteries(VARIANT_FALSE)?;
            settings.SetExecutionTimeLimit(&"PT0S".into())?;

            if let Some(previous) = previous_task {
                // An empty trigger collection preserves the user's disabled autostart setting.
                task.SetTriggers(&previous.Definition()?.Triggers()?)?;
            } else {
                task.Triggers()?.Create(TASK_TRIGGER_LOGON)?;
            }

            let actions = task.Actions()?;
            let exec_action: IExecAction2 = actions.Create(TASK_ACTION_EXEC)?.cast()?;
            exec_action.SetPath(&service_path.to_string_lossy().to_string().into())?;
            exec_action.SetArguments(&"--startup".into())?;

            let mut task_xml = BSTR::new();
            task.XmlText(&mut task_xml)?;
            Self::register_task(
                &root_folder,
                &format!("{GROUP_FOLDER}\\{SERVICE_TASK_NAME}"),
                &task_xml,
            )?;
            // Keep the legacy entry until the replacement is registered successfully.
            if let Some(folder) = seelen_folder
                && let Err(err) =
                    optional_scheduler_entry(folder.DeleteTask(&OLD_APP_TASK_NAME.into(), 0))
            {
                log::warn!("Failed to remove legacy startup task {OLD_APP_TASK_NAME}: {err:?}");
            }
            Ok(())
        })
    }

    fn set_run_on_logon(&self, enabled: bool) -> Result<()> {
        Com::run_with_context(|| unsafe {
            let task_service = Self::get_task_service()?;
            let seelen_folder = task_service.GetFolder(&GROUP_FOLDER.into())?;
            let task = seelen_folder.GetTask(&SERVICE_TASK_NAME.into())?;
            let task = task.Definition()?;
            let triggers = task.Triggers()?;
            triggers.Clear()?;
            if enabled {
                triggers.Create(TASK_TRIGGER_LOGON)?;
            }
            let mut task_xml = BSTR::new();
            task.XmlText(&mut task_xml)?;
            Self::register_task(&seelen_folder, SERVICE_TASK_NAME, &task_xml)?;
            Ok(())
        })
    }

    fn unregister_service(&self) -> Result<()> {
        Com::run_with_context(|| unsafe {
            let task_service = Self::get_task_service()?;
            if let Ok(seelen_folder) = task_service.GetFolder(&GROUP_FOLDER.into()) {
                let _ = seelen_folder.DeleteTask(&SERVICE_TASK_NAME.into(), 0);
            }
            Ok(())
        })
    }
}

fn optional_scheduler_entry<T>(result: windows_core::Result<T>) -> windows_core::Result<Option<T>> {
    match result {
        Ok(entry) => Ok(Some(entry)),
        Err(err)
            if err.code() == ERROR_FILE_NOT_FOUND.to_hresult()
                || err.code() == ERROR_PATH_NOT_FOUND.to_hresult() =>
        {
            Ok(None)
        }
        Err(err) => Err(err),
    }
}

#[cfg(test)]
mod tests {
    use windows::Win32::Foundation::ERROR_ACCESS_DENIED;
    use windows_core::Error;

    use super::*;

    #[test]
    fn scheduler_lookup_only_treats_missing_entries_as_absent() {
        assert_eq!(optional_scheduler_entry(Ok(42)).unwrap(), Some(42));
        for missing in [ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND] {
            let error = Error::from_hresult(missing.to_hresult());
            assert_eq!(optional_scheduler_entry::<()>(Err(error)).unwrap(), None);
        }
        let access_denied = ERROR_ACCESS_DENIED.to_hresult();
        let error = Error::from_hresult(access_denied);
        assert_eq!(
            optional_scheduler_entry::<()>(Err(error))
                .unwrap_err()
                .code(),
            access_denied
        );
    }
}
