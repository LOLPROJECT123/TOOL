# Sandboxed commands on Linux and macOS

Sandboxed commands work on a project's files and read its git history; its git
folders, settings and hooks are changed from a normal terminal.

Your own git, editor and terminal work as usual while a command runs: TOOL
locks nothing of yours.

## What works and what does not

In a sandboxed command you can edit files and read git (status, diff, log,
show, blame, grep).

What does not work:

- Anything that writes into a git folder: `add`, `commit`, `switch`, `merge`,
  `stash`, `tag`, `rebase`, `gc`, `config`, `remote add`. Git reports that it
  cannot write, and TOOL adds one line about it. Commits are not possible in
  sandboxed commands: run these in a normal terminal.
- Every git folder of the project (`.git`, nested repositories) and every hooks
  folder is read-only for the command as a whole.
- With `core.hooksPath` or `init.templateDir` naming a folder in the project, a
  command cannot change anything in it.
- These settings are read from `~/.gitconfig`, `~/.config/git/config`, the
  system files and, when they are set, the files that `GIT_CONFIG_GLOBAL`,
  `GIT_CONFIG_SYSTEM` and `XDG_CONFIG_HOME` name. A variable adds a file and
  takes none away. Every folder any of them names counts, and so does the one
  `GIT_TEMPLATE_DIR` names.
- Submodule folders that aren't set up yet are read-only for sandboxed
  commands. TOOL finds them in each repository's `index` file, without starting
  git. With a sparse index git is asked for the folder trees. In a very large
  project the first command after TOOL starts, or after a checkout that changes
  a folded folder, can take several seconds; past 10 seconds it isn't started
  and says so.

A command is not started when TOOL cannot be certain that it can keep these
folders as they are; the message says why. Cases you can fix yourself (where
one says to run git or a hook tool: if this repository is yours, run it in a
normal terminal; if a command made it, look at its settings and hooks first, or
remove it):

- A hook is a link that leads into a git folder, into the command's own home
  folder or to nothing, or a hooks folder is itself a link: replace the link by
  a copy (see below).
- The folder you opened is itself a git folder (a bare repository): open a
  folder with a working tree instead.
- `init.templateDir` or `GIT_TEMPLATE_DIR` is a relative path, or
  `GIT_CONFIG_GLOBAL`, `GIT_CONFIG_SYSTEM` or `XDG_CONFIG_HOME` is one: write it
  in full.
- One of those three variables names a settings file in the project that is not
  there: create it, or unset the variable.
- A folder written with `:(optional)` is in the project and not there: take the
  prefix out, or make the folder yourself. git then uses it. TOOL reads
  `:(optional)` as git 2.52 and later do; if an older git is also used on this
  computer, take the prefix out.
- A settings file git looks for is not there and would be made in the project,
  also through a link (the project is your home folder, or a settings folder
  links into it): create it (empty), or open a folder that does not hold that
  place.
- TOOL cannot tell whether a command could make a settings file or an
  `:(optional)` folder: your account can't read a folder on the way to it (give
  it read access, or change the variable that names it), or the project is on a
  disk that gives folders no numbers TOOL can use (open it on another disk).
  Restart TOOL after changing a variable.
- A file in the project is a second name (a hard link) of a git settings file
  outside it: remove that name, or make it a copy.
- `core.hooksPath` or `init.templateDir` names a folder in the project that does
  not exist (husky before its install, for example): create it (empty), or run
  the hook tool's own install.
- A submodule folder is missing or is a link: make it again as an empty folder,
  or run `git submodule update --init`.
- Linux only: a sparse checkout leaves a submodule's folder out and it is not
  there. Check that folder out (`git sparse-checkout add`). macOS runs the
  command, as no `.git` can be made in the project.
- A repository's `index` cannot be read: run `git status`.
- A sparse index folds away more than TOOL lists: run
  `git sparse-checkout reapply --no-sparse-index`.
- A link on the way to TOOL's data folder lies in the project (commands that
  may write): open another folder. This holds on Windows too.

Commands also stay refused in these cases until you repair them:

- **Too many files** (more than a million files and folders in the project):
  open a smaller folder, or move generated files out of it.
- **A folder that cannot be read**, because of its permissions or because its
  path is too long: give yourself read access, or remove or shorten it.
- **Broken settings** of any repository in the project: the message names the
  file. Correct it, or remove that repository.
- **A missing include:** a settings file names a file of the project that is not
  there (`include.path`). Create it, or remove the line.
- **A settings or pointer file that is not a plain file or is larger than
  1 MiB:** replace it by a plain file.
- **A link directly in a git folder, or a settings file or `index` with a second
  name** (a hard link): replace it by a real copy.

So that hook tools do not try to install hooks, sandboxed commands get
`HUSKY=0`, `HUSKY_SKIP_INSTALL=1`, `SKIP_INSTALL_SIMPLE_GIT_HOOKS=1` and
`CARGO_HUSKY_DONT_INSTALL_HOOKS=true`, unless the run sets them itself.

## The read, write and edit tools

The tools that read, write and edit a file open each folder on the way from the
one before it, and check the file they opened before they read or change it.
Links inside the project work: relative links, links written as a full path
into the project (as you opened it, or with its links resolved), links to
files, and up to 40 links one after the other. Refused are a link that leads
out of the project (also one that leaves and comes back), a full path that
names the project folder some third way, and a named pipe, device or socket. A
folder you may pass through but not list cannot be passed. A file more than 64
folders below the project folder is refused. If a name keeps changing while a
tool opens it, the tool says "changed while TOOL was opening it": try again.

Search (`file_search`, and Search in Code Mode) lists a folder and opens each
name from that folder. It passes over links, pipes, devices, sockets, files
over 2 MiB, and folders more than 64 below the project folder. Reading and
editing lines in Code Mode work as the read and edit tools do. The pages'
searches (cited search, the Library, the Codex page) open files the same way.

## Linux (bubblewrap)

- A sandboxed command does not see TOOL's own data folder; where the project
  holds it, the folder is empty and read-only for the command. The data folder
  itself cannot be opened as the project. For a command that may write, each
  folder above it is its own mount: a move across it says "cross-device".
- A settings file in the project that `.git/config` includes (`include.path`)
  stops commands that may write: move it into `.git` or out of the project.
- A git settings file of yours that lies in the project (for example
  `~/.gitconfig` linked into a dotfiles repository you opened) stops commands
  that may write: keep a copy outside the project instead of the link.
- A new repository that a command makes in the project is part of the command's
  work: look at it before you run git in it. After a command that may write, TOOL looks
  through the project and names new repositories whose settings or hooks could
  start programs, or says that it could not look. It names what commands make or
  point at, not a repository-like folder that a project ships and nobody points at.
- Each folder above a git or hooks folder is its own mount for the command: a
  direct rename or hard link across it fails with "cross-device", while `mv`
  works.
- A command starts in the folders TOOL looked at: before it starts, TOOL looks
  inside its new sandbox at what was mounted there. When a folder has changed
  in between, the command is not run and says which one; try again. When the
  sandbox cannot be looked at, the command is not run and says so; the
  gateway's log says why, with bubblewrap's own message about setting up the
  sandbox.
- That look needs Linux 5.8 or newer and a bubblewrap that can report on a run
  (TOOL tries it once when it starts). Where it cannot be made, and for a
  project with a disk or volume mounted on one of its folders, some commands
  wait for others instead, as described in the next two points.
- A repository or hooks folder that appears in the project while a command that
  may write is still running there (after `git init` or `git clone`, for
  example) makes new commands that may write wait: they are not run and say so.
  Wait until the running command has ended, or stop it, then run them again.
- Commands in a project and commands in a folder inside it wait for each other
  when the project's command doesn't keep that folder, for example a copy of
  the project for an agent that was made while a command was running. Read-only
  commands count here too: one waits for a command that may write around it,
  and one in such a folder makes commands that may write in the project wait.
  In the same folder a read-only command makes nobody wait. For a moment after
  a command ended, was stopped or ran out of time, a new one may be asked to
  try again.

Without bubblewrap there is no sandbox: commands run as your user, the tier
shown in TOOL says so, and git folders are not kept read-only. With bubblewrap
installed but user namespaces turned off, commands are not run.

## macOS (Seatbelt)

- A project that holds TOOL's data folder, or is it, starts no command: open
  another folder. A project inside the data folder works.

- A new repository cannot be made in the project: `git init`, `git clone` and
  `git worktree add` into it fail. Run them in a normal terminal. TOOL's own
  worktrees are not affected.
- `core.hooksPath` and `init.templateDir` have to spell a folder in the project
  with the letter case the disk uses.
- On a macOS version that does not accept a rule TOOL needs for this, commands
  are not run.
- A git settings file of yours that lies in the project is read-only for the
  command.
- The rules for which files a command may read also cover second names (hard
  links) of files.
- A command cannot open apps, files or web addresses (`open`), send events to
  other apps (`osascript` with `tell application`), add jobs (`launchctl`),
  read or change your settings (`defaults`) or use the clipboard. The program
  that tried prints its own error. Do such a step in a normal terminal.
- A command can use the graphics card for calculations. For that it reaches
  one macOS service more, the one that prepares programs for the card
  (`com.apple.MTLCompilerService`).
- A run gets no `TMPDIR` of its own. A compiler may need one: start the command
  with `export TMPDIR="$HOME"`.
- A command can signal only the programs it started, and does not see the
  details of other programs. Stop in TOOL ends a run as before.

## If TOOL says the hooks folder is a link

This applies to both systems. TOOL does not run commands while the hooks folder
is itself a link, or while a hook file has a second name (a hard link) outside
the hooks folders. There is no setting to allow it. Copy the hooks in instead,
from a normal terminal, in the project's top folder.

**The hooks folder is a link.** Either keep a copy in the project and point git
to it:

```sh
mkdir githooks
cp -RL .git/hooks/. githooks/
rm .git/hooks
git config core.hooksPath githooks
```

The link at `.git/hooks` has to go too: TOOL looks at that folder even when
`core.hooksPath` names another. Write `.git/hooks` without a slash at the end,
so that only the link is removed. If instead `core.hooksPath` names the linked
folder, copy from that folder and leave `.git/hooks` as it is. Or replace the
link by a real folder with the same files:

```sh
cp -RL .git/hooks .git/hooks.copy
rm .git/hooks
mv .git/hooks.copy .git/hooks
```

The folder the link led to is not changed. Changes made there later no longer
arrive by themselves: copy them again.

**A hook file is a link or has a second name.** Replace it by a real copy (here
for `pre-commit`):

```sh
cp -p .git/hooks/pre-commit .git/hooks/pre-commit.new
mv -f .git/hooks/pre-commit.new .git/hooks/pre-commit
```

**Hooks that come from a tool** (husky, pre-commit, lefthook) may be set up
again by that tool, for example when packages are installed. If TOOL shows the
message again, set the tool to copy its hooks instead of linking them if it can,
or repeat the steps after the tool has run.

## One gateway per data folder

Run one gateway for one data folder. What TOOL keeps there about sandboxed
runs belongs to that gateway.
