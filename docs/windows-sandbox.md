# The Windows sandbox and the device check

On Windows, commands run in an AppContainer with no capabilities and no network.
git also needs two Windows devices:

- the **NUL device**, which git opens when it starts;
- the **mount point manager**, which tells git the drive letter of its folder.

Some Windows systems let sandboxed programs use both, and some do not.

## Limits on a command

Each command and everything it starts share these limits:

- at most 8 processes at a time;
- together at most three quarters of the computer's memory (at least 2 GB; 8 GB
  if the computer's memory size cannot be read). This counts the memory Windows
  has promised to the processes (committed), not only what they have touched.
  A program that asks for more is refused by Windows, and usually fails with its
  own "out of memory" error; TOOL does not add a message of its own;
- they all end when the command ends or is stopped.

If Windows does not accept the limits, the command is not run.

## What a command is

A command is one program with its arguments; there is no shell in between.

- `|`, `&&`, `>` and the like are not understood: the program gets them as
  ordinary arguments (unless the program you name is itself a shell). `echo`
  and `mkdir` are run by `cmd.exe`, and are refused with such characters or
  quotes.
- Arguments of `mkdir` and `echo` arrive as given: from a background command's
  list, `mkdir` with `a b` or `a,b` makes one folder of that name, and `a/b`
  is a path. What cannot be passed on that way is refused before anyone is
  asked to approve it. In a one-line command, `mkdir` still reads `,`, `;` and
  `=` as separators.
- A command given as one line is split at spaces. Quotes do not group words;
  they are passed on as typed. A background command takes its arguments as a
  list, so a space stays inside its argument there.
- Only `.exe` and `.com` programs are found. `.cmd` and `.bat` programs, such
  as `npm`, are not.
- PowerShell doesn't start in the project folder. For files, use full paths, or
  `[Environment]::CurrentDirectory`.
- A program a PowerShell script starts by name, with `&` and a path, or in a
  pipe doesn't run. The script can still report success.
- Two ways work. Run the program directly as the command. Or, in the script:

  ```powershell
  $i = [Diagnostics.ProcessStartInfo]::new(<full path of the program>, <arguments>)
  $i.UseShellExecute = $false
  $i.WorkingDirectory = <folder>
  $p = [Diagnostics.Process]::Start($i)
  $p.WaitForExit()
  $p.ExitCode
  ```

- Some of PowerShell's own commands can be missing in the sandbox;
  `Get-Location` and `Start-Process` were on GitHub's Windows Server
  machines. Where PowerShell has `Start-Process`, it works too, with
  `-NoNewWindow -Wait -PassThru -WorkingDirectory <folder>`.
- TOOL says this with each PowerShell result, except that of a foreground
  command stopped at its time limit.

## Node.js

Tried with Node.js 26.15.0.

- `node --version` and `node -e` run.
- A script file doesn't start without options. It runs as
  `node --preserve-symlinks --preserve-symlinks-main script.js`.
- Node's own tests run as
  `node --preserve-symlinks --preserve-symlinks-main --test --test-isolation=none`.
  Without `--test-isolation=none` they don't finish.
- `npm` doesn't work.
- Starting other programs from a Node script mostly doesn't work: starting
  `node` fails, and a start that captures the program's output (the usual way)
  doesn't finish. Starting `cmd.exe` with `stdio` set to `inherit` or `ignore`
  did work.

## What was tested

The check decides on your computer. This is only what has been seen.

| Windows | NUL device and mount point manager | git in the sandbox |
| --- | --- | --- |
| Windows Server 2022 and 2025, as GitHub's test machines have them | Both denied (Windows error 5) | Not started |
| The one Windows 11 computer tested | Both allowed | Not refused by the check |
| Other Windows versions | Not tested | Not tested |

On those Windows Server machines, the two other programs tried that discard
output through NUL failed there too: `cmd.exe` writing to `NUL` got "Access is
denied.", and Python writing to `os.devnull` got a `PermissionError`.

The tests use Git for Windows 2.56.1. Older versions were not tested, and TOOL
does not require a version.

On Windows Server 2022 and 2025 test machines, even with both devices allowed,
git could not start its MSYS shell in the AppContainer (`0xC0000022` or silent
exit `66`), so git hooks, `!` aliases and helper scripts did not run there.
TOOL prepends a plain notice to the command's error output (`GIT_SHELL_BLOCKED_NOTICE`)
without relaxing AppContainer rights.

On Windows 11 Enterprise Build 26300 (`10.0.26300`), the check
`git_starting_a_shell_in_the_sandbox_runs_or_explains_block` reported
`SH_IN_SANDBOX not tried: git is installed for one user, which the sandbox cannot run`.
Because Git for Windows on that machine was a per-user install, whether a
machine-wide install under `C:\Program Files` can start an MSYS shell in
AppContainer on Windows 11 remains untested.

## What the app does

Before the first git command in the sandbox (not when TOOL starts), it runs a
short check inside the same kind of sandbox: a copy of the gateway, in a
temporary folder of its own, tries the two devices and exits. The copy and the
folder are removed afterwards.

| Result | What happens |
| --- | --- |
| Works | git runs in the sandbox. |
| Denied | git is not started, and you are told which device is missing. Other commands still run; those that open NUL may fail. |
| Could not check | git is tried in the sandbox. This is not shown as working. |

If you stop a command while the check is running, the command ends as stopped
and never starts. The check finishes and its result is kept.

If the gateway is killed during a check, the check's temporary folder can stay
behind. At its next start the gateway removes such folders from your temp
folder. It only removes a folder that has the check's exact name, is more than
an hour old, is a real folder (not a link) and holds nothing but the checker.
Anything else is left alone.

The check changes nothing on your computer: no device, file or profile
permissions, and no administrator prompt. Nothing is ever run outside the
sandbox because a check failed.

"Works" and "denied" are kept until the gateway stops or you check again. A
check that could not be done is tried again by a later git command: 5 minutes
after the first check at the earliest, then 30 minutes after the next, three
checks in all. After that only you can have it checked again.

**Terminal & Sandbox > Sandbox health > Check again** (owner only) repeats the
check and also reports whether git and Python can start in the sandbox. If it
cannot check while the kept answer is "denied", that answer stays, and you are
told.

Programs installed only for your user, or in a folder that sandboxed programs
cannot read, do not start in the sandbox. Install them for all users (under
`C:\Program Files`).

## If the check says denied

TOOL offers no setup for this and changes nothing in Windows. It never runs the
command without the sandbox instead. Use git in a normal terminal. **Check
again** repeats the check, for example after a Windows update.

## Git in sandboxed commands

Sandboxed commands can read a repository: `git status`, `git log`, `git diff`
and `git show` work. They cannot change it. A repository's git folder is
read-only for them, with its settings and hooks, so **commits are not possible
in sandboxed commands yet**, nor `git add`, branches, stashes, `git config` or
downloads into the repository. Commit from a normal terminal. TOOL says so
under the output of a command that tried.

Your own git keeps working while a sandboxed command runs: TOOL holds no file
open and changes none of your rights. For the length of the run these stop
inheriting permissions from the folder above, and get them back afterwards:

- every git folder in the workspace, folders named by `core.hooksPath` or
  `init.templateDir`, and `.git` files: readable, not changeable;
- folders between those and the workspace: their content stays writable, the
  folders themselves cannot be renamed or removed by the command.

Submodule folders that aren't set up yet are read-only for sandboxed commands.
TOOL finds them in each repository's `index` file, without starting git. With a
sparse index git is asked for the folder trees. In a very large project the
first command after TOOL starts, or after a checkout that changes a folded
folder, can take several seconds; past 10 seconds it isn't started and says so.

A command is not started in the cases below. Where one says to run git: if this
repository is yours, run it in a normal terminal; if a command made it, look at
its settings and hooks first, or remove it.

- a git folder, a hooks folder or a folder above one is a link;
- a submodule folder is missing or is a link: make it again as an empty folder,
  or run `git submodule update --init`;
- a sparse checkout leaves a submodule's folder out and it is not there: check
  that folder out (`git sparse-checkout add`);
- a repository's `index` cannot be read: run `git status`;
- a sparse index folds away more than TOOL lists: run
  `git sparse-checkout reapply --no-sparse-index`;
- a hook, a settings file or the `index` has a second name (a hard link)
  elsewhere, or something directly in a git folder is a link;
- a file in the project is a second name of a git settings file outside it;
- a settings value names a drive without a folder separator, such as `C:hooks`;
- `init.templateDir` or `GIT_TEMPLATE_DIR` is a relative path, or
  `GIT_CONFIG_GLOBAL`, `GIT_CONFIG_SYSTEM` or `XDG_CONFIG_HOME` is not a full
  path: write it in full;
- one of those three variables names a settings file in the workspace that is
  not there: name a file outside the workspace, or unset the variable;
- a settings file git looks for is not there and would be made in the
  workspace, also through a link (your home folder as workspace, for example):
  open a folder that does not hold that place;
- TOOL cannot tell whether a command could make a settings file or an
  `:(optional)` folder: your account can't read a folder on the way to it (give
  it read access, or change the variable that names it), the project is on a
  disk that gives folders no numbers TOOL can use (open it on another disk), or
  the place is on a drive that isn't there (connect it, or change the variable or
  setting that names it: `HOME`, or `HOMEDRIVE` and `HOMEPATH`). Restart TOOL
  after changing a variable;
- a folder written with `:(optional)` is in the workspace and not there: take
  the prefix out, or make the folder yourself (git then uses it). TOOL reads
  `:(optional)` as git 2.52 and later do; if an older git is also used on this
  computer, take the prefix out;
- a settings file of yours, or one that git includes, lies in the work tree
  (keep it outside the project; a file that `.git/config` includes can go into
  `.git`);
- a git settings file of yours or of an installed git cannot be read or
  understood;
- something in a git folder has a permission of its own that lets sandboxed
  programs change it;
- a git folder holds more than 20,000 files besides its objects (Git LFS
  objects do not count either);
- your account may not change the permissions of a git folder, for example
  because another user owns it;
- a git folder cannot be opened by its number (some file systems), so it could
  not be given back afterwards;
- another version of TOOL has a record of a git folder: start the newer TOOL
  once, then run the command again;
- a file TOOL has to read for this is not a plain file, or is over 1 MiB;
- the workspace is itself a git folder, or holds TOOL's data folder;
- the drive keeps no permissions (FAT, exFAT, some network shares);
- the project is on a network share, a mapped network drive or in a WSL folder:
  copy or clone it to a local folder;
- the project's git folder is in such a place, or a path in the git settings
  that the project's `.git` leads to names one (also when that repository is
  outside the project, as for a linked worktree): clone the repository to a
  local disk. Your own git settings outside the project may name a share;
- the command gets a home folder of its own (a background command, the probe)
  and TOOL's data folder is in such a place: set `HARNESS_DATA_DIR` to a local
  folder;
- the workspace holds more than 1,000,000 files and folders. Open a smaller
  folder, or move generated files out of it.

The message says which and why.

The built-in file tools refuse a path through a link to a share, a mapped
network drive, a WSL folder, a folder inside a volume named by number or a
device, and through more links than TOOL follows. Links to folders on this
computer's own drives, and volumes mounted at a folder, work.

The tools that read, write and edit a file open each folder on the way from the
one before it, and check the file they opened before they read or change it.
Links inside the project work. Refused are a link that leads out of the project
(also one that leaves and comes back), a full path that names the project folder
some third way (through another link, a short name or a `subst` drive), and a
file more than 64 folders below the project folder. If a name is taken while a
tool makes it, the tool says "changed while TOOL was opening it": try again.

Search (`file_search`, and Search in Code Mode) lists a folder and opens each
name from that folder. It passes over links, files over 2 MiB, and folders more
than 64 below the project folder. Reading and editing lines in Code Mode work as
the read and edit tools do. While a search runs, Windows may refuse to rename a
folder above the one it is listing, as it does for any program that has
something open there. The pages' searches (cited search, the Library, the Codex
page) open files the same way.

Git settings are read from your own settings files, from the usual places Git
for Windows is installed, and from each git on `PATH` as TOOL was started, so a
`core.hooksPath` set in any of them counts. A git somewhere else is not looked
at (a portable copy that is not on `PATH`, a git on a network drive, git inside
WSL, Cygwin or MSYS2), so a `core.hooksPath` set only there does not count. If
your home folder is on a network drive, each command waits until that drive has
answered.

If `core.hooksPath` or `init.templateDir` names a folder in the workspace that
does not exist, TOOL makes it, empty, so that a command cannot.

`HUSKY=0`, `HUSKY_SKIP_INSTALL=1`, `SKIP_INSTALL_SIMPLE_GIT_HOOKS=1` and
`CARGO_HUSKY_DONT_INSTALL_HOOKS=true` are set for sandboxed commands, unless
the run sets them itself.

## How long it takes

Before each command TOOL lists the workspace and sets these permissions, and
afterwards gives them back. For a small project this is a fraction of a second.
It grows with the number of files: listing takes about a second for each
100,000 files and folders, so a project near the limit of 1,000,000 adds
several seconds to each command. A git folder with thousands of unpacked
object files adds seconds too; `git gc` packs them (if the repository is
yours, in a normal terminal; if a command made it, look at its settings and
hooks first, or remove it).

If cleaning up after a command cannot finish below a git folder that TOOL still
has a record of, it finishes there before a later command or at TOOL's next
start.

If TOOL reports that its record of a folder was damaged, run the command again
when no other sandboxed command is running. If it reports that another copy of
TOOL keeps a folder read-only and none is running, open the folder's
Properties > Security > Advanced and choose **Enable inheritance**.

## If TOOL says the hooks folder is a link

There is no setting to allow a link or a second name. Put real copies in the
project instead, from a normal Command Prompt, in the project's top folder.

**The hooks folder is a link.** Either keep a copy in the project and point git
to it:

```bat
xcopy /E /I /H .git\hooks githooks
rmdir .git\hooks
git config core.hooksPath githooks
```

Use `rmdir` without `/S`, so that only the link is removed. Or replace the link
by a real folder with the same files:

```bat
xcopy /E /I /H .git\hooks .git\hooks.copy
rmdir .git\hooks
ren .git\hooks.copy hooks
```

The folder the link led to is not changed. Changes made there later no longer
arrive by themselves: copy them again.

**A hook file is a link or has a second name.** Replace it by a copy (here for
`pre-commit`):

```bat
copy .git\hooks\pre-commit .git\hooks\pre-commit.new
move /Y .git\hooks\pre-commit.new .git\hooks\pre-commit
```

## New repositories

After a command that may write, TOOL looks
through the project and names new repositories whose settings or hooks could
start programs, or says that it could not look. It names what commands make or
point at, not a repository-like folder that a project ships and nobody points at. Look at one before you run git in it.
