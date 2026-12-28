//! `git maintenance start` and `stop`, which change the schedule of the system.

use super::{Args, Prefix, SchedulePriority, maintenance_register};
use crate::abspath::absolute_path;
use crate::cstdlib::StrCase;
use crate::ctype::isspace;
use crate::exec_cmd::git_exec_path;
use crate::lockfile::{LOCK_DIE_ON_ERROR, LOCK_NO_DEREF, LockFile};
use crate::parse_options::*;
use crate::path::{interpolate_path, safe_create_leading_directories, xdg_config_home_for};
use crate::repository::the_repository;
use crate::run_command::{ChildProcess, finish_command, run_command, start_command};
use crate::stdio::Stream;
use crate::strbuf::{getdelim, read_file, until_nul};
use crate::tempfile::{mks_tempfile_tsm, xmks_tempfile};
use crate::usage::{b, errno, strerror};
use crate::wrapper::{
    fopen_write, getenv, git_rand, is_missing_file_error, stat, unlink, warn_on_fopen_errors, write_in_full,
};
use std::cell::Cell;

const FREQUENCIES: [SchedulePriority; 3] =
    [SchedulePriority::Hourly, SchedulePriority::Daily, SchedulePriority::Weekly];

fn get_frequency(schedule: SchedulePriority) -> &'static str {
    match schedule {
        SchedulePriority::Hourly => "hourly",
        SchedulePriority::Daily => "daily",
        SchedulePriority::Weekly => "weekly",
        SchedulePriority::None => BUG!("invalid schedule {}", 0),
    }
}

/// `true` returns success, but no output.
const EXTRACONFIG: [&str; 2] = ["credential.interactive=false", "core.askPass=true"];

/// `get_extra_config_parameters()`
fn extra_config_parameters() -> String {
    EXTRACONFIG.iter().map(|s| format!("-c {s} ")).collect()
}

/// Reads the `GIT_TEST_MAINT_SCHEDULER` environment variable to mock the
/// schedulers that `git maintenance start` rely on.
///
/// For test purpose, it can be set to a comma-separated list of colon-separated
/// key/value pairs where each pair contains a scheduler and its corresponding
/// mock.
///
/// Returns the command to run for `cmd`, which is `cmd` itself if it is not
/// mocked, and whether the scheduler is available, which is only known if the
/// variable is set.
fn get_schedule_cmd(cmd: &str) -> (Vec<u8>, Option<bool>) {
    let Some(testing) = getenv("GIT_TEST_MAINT_SCHEDULER") else { return (cmd.into(), None) };
    for item in testing.split(|&c| c == b',') {
        let mut pair = item.split(|&c| c == b':');
        if let (Some(key), Some(mock), None) = (pair.next(), pair.next(), pair.next())
            && key == cmd.as_bytes()
        {
            return (mock.to_vec(), Some(true));
        }
    }
    (cmd.into(), Some(false))
}

/// A child that runs the scheduler, or its mock.
fn scheduler_child(cmd: &str) -> ChildProcess {
    let mut child = ChildProcess::new();
    let (cmd, _) = get_schedule_cmd(cmd);
    child.args(cmd.split(|&c| isspace(c)).filter(|arg| !arg.is_empty()));
    child
}

fn get_random_minute() -> u32 {
    // Use a static value when under tests.
    if getenv("GIT_TEST_MAINT_SCHEDULER").is_some() { 13 } else { git_rand() % 60 }
}

fn is_launchctl_available() -> bool {
    get_schedule_cmd("launchctl").1.unwrap_or(cfg!(target_os = "macos"))
}

fn launchctl_service_name(frequency: &str) -> String {
    format!("org.git-scm.git.{frequency}")
}

fn launchctl_service_filename(name: &str) -> Vec<u8> {
    let filename = format!("~/Library/LaunchAgents/{name}.plist");
    interpolate_path(filename.as_bytes(), true).unwrap_or_else(|| die!("failed to expand path '{}'", filename))
}

fn launchctl_boot_plist(enable: bool, filename: &[u8]) -> i32 {
    let mut child = scheduler_child("launchctl");
    child.arg(if enable { "bootstrap" } else { "bootout" });
    // SAFETY: always succeeds.
    child.arg(format!("gui/{}", unsafe { libc::getuid() }));
    child.arg(filename);
    child.no_stderr = true;
    child.no_stdout = true;
    if start_command(&mut child) != 0 {
        die!("failed to start launchctl");
    }
    finish_command(&mut child)
}

fn launchctl_remove_plist(schedule: SchedulePriority) -> i32 {
    let filename = launchctl_service_filename(&launchctl_service_name(get_frequency(schedule)));
    let result = launchctl_boot_plist(false, &filename);
    unlink(&filename);
    result
}

fn launchctl_list_contains_plist(name: &str) -> bool {
    let mut child = scheduler_child("launchctl");
    child.args(["list", name]);
    child.no_stderr = true;
    child.no_stdout = true;
    if start_command(&mut child) != 0 {
        die!("failed to start launchctl");
    }
    // Returns failure if 'name' doesn't exist.
    finish_command(&mut child) == 0
}

fn launchctl_plist(name: &str, exec_path: &[u8], schedule: SchedulePriority) -> Vec<u8> {
    let extra: String = EXTRACONFIG.iter().map(|s| format!("<string>-c</string>\n<string>{s}</string>\n")).collect();
    let mut plist = xstrfmt!(
        "<?xml version=\"1.0\"?>\n\
         <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
         <plist version=\"1.0\"><dict>\n\
         <key>Label</key><string>{}</string>\n\
         <key>ProgramArguments</key>\n\
         <array>\n\
         <string>{}/git</string>\n\
         <string>--exec-path={}</string>\n\
         {}\
         <string>for-each-repo</string>\n\
         <string>--keep-going</string>\n\
         <string>--config=maintenance.repo</string>\n\
         <string>maintenance</string>\n\
         <string>run</string>\n\
         <string>--schedule={}</string>\n\
         </array>\n\
         <key>StartCalendarInterval</key>\n\
         <array>\n",
        name,
        b(exec_path),
        b(exec_path),
        extra,
        get_frequency(schedule)
    );
    let minute = get_random_minute();
    match schedule {
        SchedulePriority::Hourly => {
            for hour in 1..=23 {
                addf!(
                    plist,
                    "<dict>\n<key>Hour</key><integer>{}</integer>\n<key>Minute</key><integer>{}</integer>\n</dict>\n",
                    hour,
                    minute
                );
            }
        }
        _ => {
            for weekday in if schedule == SchedulePriority::Daily { 1..=6 } else { 0..=0 } {
                addf!(
                    plist,
                    "<dict>\n\
                     <key>Weekday</key><integer>{}</integer>\n\
                     <key>Hour</key><integer>0</integer>\n\
                     <key>Minute</key><integer>{}</integer>\n\
                     </dict>\n",
                    weekday,
                    minute
                );
            }
        }
    }
    plist.extend_from_slice(b"</array>\n</dict>\n</plist>\n");
    plist
}

fn launchctl_schedule_plist(exec_path: &[u8], schedule: SchedulePriority) {
    let r = the_repository();
    let name = launchctl_service_name(get_frequency(schedule));
    let filename = launchctl_service_filename(&name);
    let plist = launchctl_plist(&name, exec_path, schedule);

    if safe_create_leading_directories(Some(r), &filename).is_err() {
        die!("failed to create directories for '{}'", b(&filename));
    }

    let lock_file_timeout_ms = r.config_get_ulong("gc.launchctlplistlocktimeoutms").unwrap_or(150);
    let mut lk = LockFile::new();
    let fd = lk.hold_timeout(r, &filename, LOCK_DIE_ON_ERROR, lock_file_timeout_ms as i64);

    // Does this file already exist? With the intended contents? Is it
    // registered already? Then it does not need to be re-registered.
    let mut plist2 = Vec::new();
    if stat(&filename).is_some_and(|st| st.st_size as usize == plist.len())
        && read_file(&mut plist2, &filename) >= 0
        && plist == plist2
        && launchctl_list_contains_plist(&name)
    {
        lk.rollback();
        return;
    }
    if !write_in_full(fd, &plist) || !lk.commit() {
        die_errno!("could not write '{}'", b(&filename));
    }

    // bootout might fail if not already running, so ignore
    launchctl_boot_plist(false, &filename);
    if launchctl_boot_plist(true, &filename) != 0 {
        die!("failed to bootstrap service {}", b(&filename));
    }
}

fn launchctl_update_schedule(run_maintenance: bool, _fd: i32) -> i32 {
    if run_maintenance {
        let exec_path = git_exec_path();
        FREQUENCIES.iter().for_each(|&schedule| launchctl_schedule_plist(&exec_path, schedule));
        return 0;
    }
    i32::from(FREQUENCIES.iter().any(|&schedule| launchctl_remove_plist(schedule) != 0))
}

fn is_schtasks_available() -> bool {
    get_schedule_cmd("schtasks").1.unwrap_or(false)
}

fn schtasks_task_name(frequency: &str) -> String {
    format!("Git Maintenance ({frequency})")
}

fn schtasks_remove_task(schedule: SchedulePriority) -> i32 {
    let mut child = scheduler_child("schtasks");
    child.args(["/delete", "/tn", &schtasks_task_name(get_frequency(schedule)), "/f"]);
    run_command(&mut child)
}

fn schtasks_schedule_task(exec_path: &[u8], schedule: SchedulePriority) -> i32 {
    let frequency = get_frequency(schedule);
    let mut tfile = xmks_tempfile(&xstrfmt!("{}/schedule_{}_XXXXXX", b(the_repository().common_dir()), frequency));
    let out = tfile.fdopen();
    out.write(
        b"<?xml version=\"1.0\" ?>\n\
          <Task version=\"1.4\" xmlns=\"http://schemas.microsoft.com/windows/2004/02/mit/task\">\n\
          <Triggers>\n\
          <CalendarTrigger>\n",
    );
    let hour = if schedule == SchedulePriority::Hourly { 1 } else { 0 };
    out.printf(format_args!(
        "<StartBoundary>2020-01-01T{:02}:{:02}:00</StartBoundary>\n<Enabled>true</Enabled>\n",
        hour,
        get_random_minute()
    ));
    out.write(match schedule {
        SchedulePriority::Hourly => {
            b"<ScheduleByDay>\n\
              <DaysInterval>1</DaysInterval>\n\
              </ScheduleByDay>\n\
              <Repetition>\n\
              <Interval>PT1H</Interval>\n\
              <Duration>PT23H</Duration>\n\
              <StopAtDurationEnd>false</StopAtDurationEnd>\n\
              </Repetition>\n"
        }
        SchedulePriority::Daily => {
            b"<ScheduleByWeek>\n\
              <DaysOfWeek>\n\
              <Monday />\n\
              <Tuesday />\n\
              <Wednesday />\n\
              <Thursday />\n\
              <Friday />\n\
              <Saturday />\n\
              </DaysOfWeek>\n\
              <WeeksInterval>1</WeeksInterval>\n\
              </ScheduleByWeek>\n"
        }
        _ => {
            b"<ScheduleByWeek>\n\
              <DaysOfWeek>\n\
              <Sunday />\n\
              </DaysOfWeek>\n\
              <WeeksInterval>1</WeeksInterval>\n\
              </ScheduleByWeek>\n"
        }
    });
    out.printf(format_args!(
        "</CalendarTrigger>\n\
         </Triggers>\n\
         <Principals>\n\
         <Principal id=\"Author\">\n\
         <LogonType>InteractiveToken</LogonType>\n\
         <RunLevel>LeastPrivilege</RunLevel>\n\
         </Principal>\n\
         </Principals>\n\
         <Settings>\n\
         <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>\n\
         <Enabled>true</Enabled>\n\
         <Hidden>true</Hidden>\n\
         <UseUnifiedSchedulingEngine>true</UseUnifiedSchedulingEngine>\n\
         <WakeToRun>false</WakeToRun>\n\
         <ExecutionTimeLimit>PT72H</ExecutionTimeLimit>\n\
         <Priority>7</Priority>\n\
         </Settings>\n\
         <Actions Context=\"Author\">\n\
         <Exec>\n\
         <Command>\"{}\\headless-git.exe\"</Command>\n\
         <Arguments>--exec-path=\"{}\" {} for-each-repo --keep-going --config=maintenance.repo maintenance run --schedule={}</Arguments>\n\
         </Exec>\n\
         </Actions>\n\
         </Task>\n",
        b(exec_path),
        b(exec_path),
        extra_config_parameters(),
        frequency
    ));

    let mut child = scheduler_child("schtasks");
    child.args(["/create", "/tn", &schtasks_task_name(frequency), "/f", "/xml"]);
    child.arg(tfile.path());
    tfile.close();
    child.no_stdout = true;
    child.no_stderr = true;
    if start_command(&mut child) != 0 {
        die!("failed to start schtasks");
    }
    let result = finish_command(&mut child);
    tfile.delete();
    result
}

fn schtasks_update_schedule(run_maintenance: bool, _fd: i32) -> i32 {
    let exec_path = git_exec_path();
    i32::from(FREQUENCIES.iter().any(|&schedule| {
        0 != if run_maintenance { schtasks_schedule_task(&exec_path, schedule) } else { schtasks_remove_task(schedule) }
    }))
}

fn is_crontab_available() -> bool {
    if let Some(is_available) = get_schedule_cmd("crontab").1 {
        return is_available;
    }
    // macOS has cron, but it requires special permissions and will
    // create a UI alert when attempting to run this command.
    if cfg!(target_os = "macos") {
        return false;
    }
    let mut child = scheduler_child("crontab");
    child.arg("-l");
    child.no_stdin = true;
    child.no_stdout = true;
    child.no_stderr = true;
    child.silent_exec_failure = true;
    if start_command(&mut child) != 0 {
        return false;
    }
    // Ignore exit code, as an empty crontab will return error.
    finish_command(&mut child);
    true
}

const BEGIN_LINE: &str = "# BEGIN GIT MAINTENANCE SCHEDULE";
const END_LINE: &str = "# END GIT MAINTENANCE SCHEDULE";

/// Uses the file `fd` for the current schedule.
fn crontab_update_schedule(run_maintenance: bool, fd: i32) -> i32 {
    let minute = get_random_minute();
    let mut crontab_list = scheduler_child("crontab");
    crontab_list.arg("-l");
    crontab_list.in_ = -1;
    // SAFETY: only duplicates a descriptor.
    crontab_list.out = unsafe { libc::dup(fd) };
    if start_command(&mut crontab_list) != 0 {
        return error!("failed to run 'crontab -l'; your system might not support 'cron'");
    }

    // Ignore exit code, as an empty crontab will return error.
    finish_command(&mut crontab_list);

    let Some(mut tmpedit) = mks_tempfile_tsm(b".git_cron_edit_tmpXXXXXX", 0, 0o600) else {
        return error!("failed to create crontab temporary file");
    };
    let cron_in = tmpedit.fdopen();

    // Read from the .lock file, filtering out the old
    // schedule while appending the new schedule.
    // SAFETY: only descriptors and offsets are involved.
    let list = unsafe {
        libc::lseek(fd, 0, libc::SEEK_SET);
        libc::dup(fd)
    };
    if list < 0 {
        // Reading nothing here would drop the user's other entries.
        tmpedit.delete();
        return error!("failed to open temporary file");
    }
    let mut cron_list = Stream::from_fd(list);
    let mut line = Vec::new();
    let mut in_old_region = false;
    while getdelim(&mut line, &mut cron_list, b'\n') {
        let line = until_nul(&line);
        if !in_old_region && line == BEGIN_LINE.as_bytes() {
            in_old_region = true;
        } else if in_old_region && line == END_LINE.as_bytes() {
            in_old_region = false;
        } else if !in_old_region {
            cron_in.printf(format_args!("{}\n", b(line)));
        }
    }
    cron_list.close();

    if run_maintenance {
        let exec_path = git_exec_path();
        cron_in.printf(format_args!(
            "{}\n\
             # The following schedule was created by Git\n\
             # Any edits made in this region might be\n\
             # replaced in the future by a Git command.\n\n",
            BEGIN_LINE
        ));
        for (hour, weekday, frequency) in [("1-23", "*", "hourly"), ("0", "1-6", "daily"), ("0", "0", "weekly")] {
            cron_in.printf(format_args!(
                "{} {} * * {} \"{}/git\" --exec-path=\"{}\" {} for-each-repo --keep-going \
                 --config=maintenance.repo maintenance run --schedule={}\n",
                minute,
                hour,
                weekday,
                b(&exec_path),
                b(&exec_path),
                extra_config_parameters(),
                frequency
            ));
        }
        cron_in.printf(format_args!("\n{}\n", END_LINE));
    }
    cron_in.flush();

    let mut crontab_edit = scheduler_child("crontab");
    crontab_edit.arg(tmpedit.path());
    let result = if start_command(&mut crontab_edit) != 0 {
        error!("failed to run 'crontab'; your system might not support 'cron'")
    } else if finish_command(&mut crontab_edit) != 0 {
        error!("'crontab' died")
    } else {
        0
    };
    tmpedit.delete();
    result
}

fn is_systemd_timer_available() -> bool {
    if let Some(is_available) = get_schedule_cmd("systemctl").1 {
        return is_available;
    }
    let mut child = ChildProcess::new();
    child.args(["systemctl", "--user", "list-timers"]);
    child.no_stdin = true;
    child.no_stdout = true;
    child.no_stderr = true;
    child.silent_exec_failure = true;
    start_command(&mut child) == 0 && finish_command(&mut child) == 0
}

/// The path of a unit file `git-maintenance@<instance>.<suffix>`.
fn systemd_unit_path(instance: &str, suffix: &str) -> Vec<u8> {
    xdg_config_home_for("systemd/user", &format!("git-maintenance@{instance}.{suffix}"))
        .unwrap_or_else(|| die!("$HOME not set"))
}

fn systemd_delete_unit_file(instance: &str, suffix: &str) -> i32 {
    let filename = systemd_unit_path(instance, suffix);
    if unlink(&filename) != 0 && !is_missing_file_error(errno()) {
        return error_errno!("failed to delete '{}'", b(&filename));
    }
    0
}

fn systemd_write_unit_file(filename: &[u8], unit: &[u8]) -> i32 {
    if safe_create_leading_directories(Some(the_repository()), filename).is_err() {
        return error!("failed to create directories for '{}'", b(filename));
    }
    let Some(mut file) = fopen_write(filename, libc::O_TRUNC) else {
        warn_on_fopen_errors(filename);
        return -1;
    };
    file.write(unit);
    if file.error() {
        return error!("failed to write to '{}'", b(filename));
    }
    if !file.close() {
        return error_errno!("failed to flush '{}'", b(filename));
    }
    0
}

/// Write the schedule information into a git-maintenance@<schedule>.timer
/// file using a custom minute. This timer file cannot use the templating
/// system, so we generate a specific file for each.
fn systemd_timer_write_timer_file(schedule: SchedulePriority, minute: u32) -> i32 {
    let schedule_pattern = match schedule {
        SchedulePriority::Hourly => format!("*-*-* 1..23:{minute:02}:00"),
        SchedulePriority::Daily => format!("Tue..Sun *-*-* 0:{minute:02}:00"),
        SchedulePriority::Weekly => format!("Mon 0:{minute:02}:00"),
        SchedulePriority::None => BUG!("Unhandled schedule_priority"),
    };
    let unit = xstrfmt!(
        "# This file was created and is maintained by Git.\n\
         # Any edits made in this file might be replaced in the future\n\
         # by a Git command.\n\
         \n\
         [Unit]\n\
         Description=Optimize Git repositories data\n\
         \n\
         [Timer]\n\
         OnCalendar={}\n\
         Persistent=true\n\
         \n\
         [Install]\n\
         WantedBy=timers.target\n",
        schedule_pattern
    );
    systemd_write_unit_file(&systemd_unit_path(get_frequency(schedule), "timer"), &unit)
}

/// No matter the schedule, we use the same service and can make use of the
/// templating system. When installing git-maintenance@<schedule>.timer,
/// systemd will notice that git-maintenance@.service exists as a template
/// and will use this file and insert the <schedule> into the template at
/// the position of "%i".
fn systemd_timer_write_service_template(exec_path: &[u8]) -> i32 {
    let unit = xstrfmt!(
        "# This file was created and is maintained by Git.\n\
         # Any edits made in this file might be replaced in the future\n\
         # by a Git command.\n\
         \n\
         [Unit]\n\
         Description=Optimize Git repositories data\n\
         \n\
         [Service]\n\
         Type=oneshot\n\
         ExecStart=\"{}/git\" --exec-path=\"{}\" {} for-each-repo --keep-going --config=maintenance.repo maintenance run --schedule=%i\n\
         LockPersonality=yes\n\
         MemoryDenyWriteExecute=yes\n\
         NoNewPrivileges=yes\n\
         RestrictAddressFamilies=AF_UNIX AF_INET AF_INET6 AF_VSOCK\n\
         RestrictNamespaces=yes\n\
         RestrictRealtime=yes\n\
         RestrictSUIDSGID=yes\n\
         SystemCallArchitectures=native\n\
         SystemCallFilter=@system-service\n",
        b(exec_path),
        b(exec_path),
        extra_config_parameters()
    );
    systemd_write_unit_file(&systemd_unit_path("", "service"), &unit)
}

fn systemd_timer_enable_unit(enable: bool, schedule: SchedulePriority, minute: u32) -> i32 {
    // Disabling the systemd unit while it is already disabled makes
    // systemctl print an error.
    // Let's ignore it since it means we already are in the expected state:
    // the unit is disabled.
    //
    // On the other hand, enabling a systemd unit which is already enabled
    // produces no error.
    if enable && systemd_timer_write_timer_file(schedule, minute) != 0 {
        return -1;
    }

    let mut child = scheduler_child("systemctl");
    child.no_stderr = !enable;
    child.args(["--user", if enable { "enable" } else { "disable" }, "--now"]);
    child.arg(format!("git-maintenance@{}.timer", get_frequency(schedule)));
    if start_command(&mut child) != 0 {
        return error!("failed to start systemctl");
    }

    // Disabling an already disabled systemd unit makes
    // systemctl fail.
    // Let's ignore this failure.
    //
    // Enabling an enabled systemd unit doesn't fail.
    if finish_command(&mut child) != 0 && enable {
        return error!("failed to run systemctl");
    }
    0
}

/// A previous version of Git wrote the timer units as template files.
/// Clean these up, if they exist.
fn systemd_timer_delete_stale_timer_templates() {
    let filename = systemd_unit_path("", "timer");
    if unlink(&filename) != 0 && !is_missing_file_error(errno()) {
        warning!("failed to delete '{}'", b(&filename));
    }
}

fn systemd_timer_delete_units() -> i32 {
    let minute = get_random_minute();
    // Purposefully not short-circuited to make sure all are called.
    let mut ret = 0;
    for schedule in FREQUENCIES {
        ret |= systemd_timer_enable_unit(false, schedule, minute);
    }
    systemd_timer_delete_stale_timer_templates();
    for schedule in FREQUENCIES {
        ret |= systemd_delete_unit_file(get_frequency(schedule), "timer");
    }
    ret | systemd_delete_unit_file("", "service")
}

fn systemd_timer_setup_units() -> i32 {
    let minute = get_random_minute();
    let failed = systemd_timer_write_service_template(&git_exec_path()) != 0
        || FREQUENCIES.iter().any(|&schedule| systemd_timer_enable_unit(true, schedule, minute) != 0);
    if failed {
        systemd_timer_delete_units();
    } else {
        systemd_timer_delete_stale_timer_templates();
    }
    i32::from(failed)
}

fn systemd_timer_update_schedule(run_maintenance: bool, _fd: i32) -> i32 {
    if run_maintenance { systemd_timer_setup_units() } else { systemd_timer_delete_units() }
}

struct SchedulerFn {
    name: &'static str,
    is_available: fn() -> bool,
    update_schedule: fn(bool, i32) -> i32,
}

/// Indices into [`SCHEDULER_FN`]
#[derive(Clone, Copy, PartialEq, Eq)]
enum Scheduler {
    Cron,
    Systemd,
    Launchctl,
    Schtasks,
}

const SCHEDULER_FN: [SchedulerFn; 4] = [
    SchedulerFn { name: "crontab", is_available: is_crontab_available, update_schedule: crontab_update_schedule },
    SchedulerFn {
        name: "systemctl",
        is_available: is_systemd_timer_available,
        update_schedule: systemd_timer_update_schedule,
    },
    SchedulerFn { name: "launchctl", is_available: is_launchctl_available, update_schedule: launchctl_update_schedule },
    SchedulerFn { name: "schtasks", is_available: is_schtasks_available, update_schedule: schtasks_update_schedule },
];

/// `parse_scheduler()`: `Some(None)` is "auto".
fn parse_scheduler(value: &[u8]) -> Option<Option<Scheduler>> {
    Some(match value {
        v if v.strcaseeq(b"auto") => None,
        v if v.strcaseeq(b"cron") || v.strcaseeq(b"crontab") => Some(Scheduler::Cron),
        v if v.strcaseeq(b"systemd") || v.strcaseeq(b"systemd-timer") => Some(Scheduler::Systemd),
        v if v.strcaseeq(b"launchctl") => Some(Scheduler::Launchctl),
        v if v.strcaseeq(b"schtasks") => Some(Scheduler::Schtasks),
        _ => return None,
    })
}

/// `resolve_scheduler()` for "auto"
fn default_scheduler() -> Scheduler {
    if cfg!(target_os = "macos") {
        Scheduler::Launchctl
    } else if !cfg!(target_os = "linux") {
        Scheduler::Cron
    } else if is_systemd_timer_available() {
        Scheduler::Systemd
    } else if is_crontab_available() {
        Scheduler::Cron
    } else {
        die!("neither systemd timers nor crontab are available")
    }
}

/// `update_background_schedule()`: removes all schedules but that of `enable`,
/// which is added.
fn update_background_schedule(enable: Option<Scheduler>) -> i32 {
    let r = the_repository();
    let lock_path = [r.objects().source().base().path(), b"/schedule"].concat();
    let mut lk = LockFile::new();
    if lk.hold(r, &lock_path, LOCK_NO_DEREF) < 0 {
        return if errno() == libc::EEXIST {
            error!(
                "unable to create '{}.lock': {}.\n\n\
                 Another scheduled git-maintenance(1) process seems to be running in this\n\
                 repository. Please make sure no other maintenance processes are running and\n\
                 then try again. If it still fails, a git-maintenance(1) process may have\n\
                 crashed in this repository earlier: remove the file manually to continue.",
                b(&absolute_path(&lock_path)),
                strerror(errno())
            )
        } else {
            error_errno!("cannot acquire lock for scheduled background maintenance")
        };
    }

    let enable = enable.map(|scheduler| scheduler as usize);
    for (i, scheduler) in SCHEDULER_FN.iter().enumerate() {
        if enable != Some(i) && (scheduler.is_available)() {
            (scheduler.update_schedule)(false, lk.fd());
        }
    }
    let result = enable.map_or(0, |scheduler| (SCHEDULER_FN[scheduler].update_schedule)(true, lk.fd()));
    lk.rollback();
    result
}

pub fn maintenance_start(mut args: Args, prefix: Prefix) -> i32 {
    const USAGE: &[&str] = &["git maintenance start [--scheduler=<scheduler>]"];
    let scheduler = Cell::new(None);
    let options =
        [opt_callback(0, "scheduler", "scheduler", "scheduler to trigger git maintenance run", |_, arg, _| {
            let arg = arg.unwrap_or_default();
            let Some(value) = parse_scheduler(arg) else {
                return error!("unrecognized --scheduler argument '{}'", b(arg));
            };
            scheduler.set(value);
            0
        })
        .flags(PARSE_OPT_NONEG)];
    parse_options(&mut args, prefix, &options, USAGE, 0);
    if !args.is_empty() {
        usage_with_options(USAGE, &options);
    }

    let scheduler = scheduler.get().unwrap_or_else(default_scheduler);
    if !(SCHEDULER_FN[scheduler as usize].is_available)() {
        die!("{} scheduler is not available", SCHEDULER_FN[scheduler as usize].name);
    }

    if update_background_schedule(Some(scheduler)) != 0 {
        die!("failed to set up maintenance schedule");
    }

    if maintenance_register(vec![b"register".to_vec()], None) != 0 {
        warning!("failed to add repo to global config");
    }
    0
}

pub fn maintenance_stop(mut args: Args, prefix: Prefix) -> i32 {
    const USAGE: &[&str] = &["git maintenance stop"];
    parse_options(&mut args, prefix, &[], USAGE, 0);
    if !args.is_empty() {
        usage_with_options(USAGE, &[]);
    }
    update_background_schedule(None)
}
