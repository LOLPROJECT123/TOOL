# The Windows sandbox and the device check

On Windows, commands run in an AppContainer with no capabilities and no network.
git also needs two Windows devices:

- the **NUL device**, which git opens when it starts;
- the **mount point manager**, which tells git the drive letter of its folder.

Windows 11 (24H2 and later) allows sandboxed programs to use both. Windows
Server 2022 and 2025, as installed, do not.

## What the app does

Before the first git command in the sandbox, it runs a short check inside the
same kind of sandbox: a copy of the gateway, in a temporary folder of its own,
tries the two devices and exits. The copy and the folder are removed afterwards.

| Result | What happens |
| --- | --- |
| Works | git runs in the sandbox. |
| Denied | git is not started, and you are told which device is missing. Other commands still run; those that open NUL may fail. |
| Could not check | git is tried in the sandbox. This is not shown as working. |

The check changes nothing on your computer: no device, file or profile
permissions, and no administrator prompt. Nothing is ever run outside the
sandbox because a check failed.

The result is kept until the gateway stops. **Terminal & Sandbox > Sandbox
health > Check again** (owner only) repeats it and also reports whether git and
Python can start in the sandbox.

Programs installed only for your user, or in a folder that sandboxed programs
cannot read, do not start in the sandbox. Install them for all users (under
`C:\Program Files`).
