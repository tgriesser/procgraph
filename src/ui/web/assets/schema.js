// Field definitions for the editor's forms. Help text follows the README's config reference.

const service = (data) => data?.kind === 'service';

export const TASK_FIELDS = [
  { key: 'description', label: 'Description', type: 'text', help: 'Shown in `procgraph list`, the TUI and the dashboard.' },
  {
    key: 'kind',
    label: 'Kind',
    type: 'select',
    options: ['oneshot', 'service'],
    default: 'oneshot',
    help: '`oneshot` runs to completion and is satisfied when it exits 0. `service` is long-lived.',
    rerender: true,
  },
  { key: 'cmd', label: 'Command', type: 'code', required: true, help: 'Required unless the task only waits for a `ready_when` check. Shell command, run with `settings.shell` in its own process group. Only matrix variables like `${pkg}` are substituted; everything else is left to the shell.' },
  { key: 'depends_on', label: 'Depends on', type: 'refs', refs: 'tasks', oneOrMany: true, help: 'Tasks, matrix groups (every instance) or matrix instances that must be satisfied first.' },
  { key: 'ready_on', label: 'Ready when output matches', type: 'text', mono: true, placeholder: 'listening on', help: 'Regex matched against each output line (ANSI stripped). Without it, a service is ready as soon as it starts.' },
  {
    key: 'ready_when',
    label: 'Ready when check passes',
    type: 'probe',
    help: 'Polled until it passes: a TCP port accepting connections, an http:// URL answering 2xx/3xx, or a command exiting 0. Services also need `ready_on` if set; oneshots must also exit 0. A task with only this and no command just waits.',
  },
  { key: 'ready_timeout', label: 'Ready timeout', type: 'duration', help: 'Fail if the task isn’t ready (or its check hasn’t passed) in this long.', show: (d) => d?.ready_on || d?.ready_when },
  { key: 'fail_on', label: 'Fail when output matches', type: 'text', mono: true, help: 'Regex. A matching line fails the task and stops it.' },
  {
    key: 'restart',
    label: 'Restart',
    type: 'select',
    options: ['never', 'on-failure', 'always'],
    default: 'never',
    help: 'Backoff starts at 500ms, doubles up to 10s, and resets once the service has stayed up for 10s.',
    show: service,
  },
  { key: 'watch', label: 'Watch', type: 'watch', help: 'Globs, relative to the task’s cwd. A change restarts a running task or re-runs a finished one.' },
  { key: 'cwd', label: 'Working directory', type: 'text', mono: true, help: 'Relative to the config file.' },
  { key: 'env', label: 'Environment', type: 'env', help: 'Applied after global, profile, target and `--set` variables. Values may use `${VAR}`, `${VAR:-default}`.' },
  { key: 'env_file', label: 'Env files', type: 'list', oneOrMany: true, mono: true, help: 'dotenv files, relative to the config file.' },
  { key: 'when', label: 'Run only when', type: 'when', help: 'All conditions must hold, otherwise the task is skipped (and counts as satisfied).' },
  { key: 'retry', label: 'Retry', type: 'retry', help: 'For oneshots. `before` must succeed before each retry, e.g. a task that recreates a database.', show: (d) => !service(d) },
  { key: 'matrix', label: 'Matrix', type: 'matrix', help: 'Runs the task once per combination of values; refer to them as `${var}`.' },
  { key: 'name', label: 'Instance name', type: 'text', mono: true, placeholder: 'task:${var}', help: 'Name template for matrix instances. The default is `<task>:<values>`.', show: (d) => d?.matrix },
  { key: 'stop_timeout', label: 'Stop timeout', type: 'duration', help: 'Grace period between SIGTERM and SIGKILL. Overrides `settings.stop_timeout`.' },
  { key: 'tty', label: 'Run in a terminal', type: 'bool', default: false, help: 'Runs the command in a pseudo-terminal, for programs that only do something (prompt, open a login page, draw progress) on a terminal. stdout and stderr arrive as one stream.' },
];

export const TARGET_FIELDS = [
  { key: 'description', label: 'Description', type: 'text' },
  { key: 'tasks', label: 'Runs', type: 'refs', refs: 'targetable', required: true, help: 'Tasks, matrix groups or other targets. Their dependencies are pulled in automatically.' },
  { key: 'profile', label: 'Profile', type: 'profile', help: 'Applies the profile’s env. Tasks with `when: { profile }` only run under it.' },
  { key: 'ready_message', label: 'Ready message', type: 'text', help: 'Shown once every task in the target is satisfied.' },
  { key: 'env', label: 'Environment', type: 'env' },
  { key: 'env_file', label: 'Env files', type: 'list', oneOrMany: true, mono: true },
];

export const PROFILE_FIELDS = [
  { key: 'description', label: 'Description', type: 'text' },
  { key: 'env', label: 'Environment', type: 'env', help: 'Applied after the top-level env, before targets and tasks.' },
  { key: 'env_file', label: 'Env files', type: 'list', oneOrMany: true, mono: true },
];

export const SETTINGS_FIELDS = [
  { key: 'shell', label: 'Shell', type: 'list', mono: true, placeholder: 'sh', help: 'How `cmd` is run, e.g. `bash`, `-lc`. Default: `sh -c`.' },
  { key: 'force_color', label: 'Force color', type: 'bool', default: true, help: 'Sets FORCE_COLOR / CLICOLOR_FORCE for children, whose output is piped.' },
  { key: 'stop_timeout', label: 'Stop timeout', type: 'duration', placeholder: '5s', help: 'Grace period between SIGTERM and SIGKILL.' },
  { key: 'port', label: 'Dashboard port', type: 'number', placeholder: '4545' },
];

export const GLOBAL_FIELDS = [
  { key: 'env', label: 'Environment', type: 'env', help: 'Exported to every task. Later layers (profile, target, task) win.' },
  { key: 'env_file', label: 'Env files', type: 'list', oneOrMany: true, mono: true, help: 'dotenv files, relative to the config file.' },
];

export const WHEN_CONDITIONS = [
  { key: 'profile', label: 'Profile is one of', type: 'profiles' },
  { key: 'env_set', label: 'Variable is set', type: 'list', mono: true },
  { key: 'env_unset', label: 'Variable is unset', type: 'list', mono: true },
  { key: 'env', label: 'Variable equals', type: 'env' },
  { key: 'file_exists', label: 'File exists', type: 'list', mono: true },
];

export const DURATION = /^\s*\d+(\.\d+)?\s*(ms|s|m|h)?\s*$/;
