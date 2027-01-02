# Outside agent runs

This is about running an agent program of your own, on a copy of your project, with a model TOOL calls for it.

**In this version nothing can be started yet.** You can turn the switch on and check a run. There is no button in the pages yet.

Every route here is for the owner only. An agent token or a phone is refused.

## The switch

Outside agent runs are off until you turn them on.

- `GET /api/agents/external/runs/switch` answers `{"on": false}`.
- `PUT /api/agents/external/runs/switch` with `{"on": true}` or `{"on": false}` changes it. Each change is in the audit log.

If TOOL cannot read the switch, it counts as off and the answer says so.

## Checking a run

`POST /api/agents/external/runs/check` says what a run would be, or why it cannot start. It starts nothing, records nothing, and asks no model.

| Field | What it is |
|---|---|
| `program` | The program, by its full path. |
| `args` | Optional. At most 32 values, each at most 4 KiB. |
| `provider`, `model_id` | The model. Nothing is chosen for you. |
| `local_only` | `true` holds the run to models on this computer. |
| `paid` | `true` if you agree to a model that costs money, for this run. |
| `minutes`, `calls`, `max_usd` | Optional. They can only lower your limits. |

A field that is not in this list is refused by name. A custom server (`openai_compat`) cannot be chosen yet, because a run names no address.

The answer shows:

- `program`: where the path you named really leads. This is the file that would run.
- `folder`: your project folder.
- `level` and `held_by`: the privacy level in force, and the switch that makes it stricter than you asked.
- `costs_money` and `price`: the price per million tokens, where it comes from and until when it counts. A paid model with no price on file is refused.
- `limits`: the minutes, model calls, tokens and dollars that would be in force.
- `seen`: a mark of all of this and of the program's content. A start with an old mark is refused, so nothing changes between what you read and what runs.

**The program would work on a copy of the last commit of your project.** Uncommitted and ignored files are not in the copy.

## When a run is refused

- The switch is off.
- This computer has no OS sandbox that confines files and blocks the network. This includes Android and iOS.
- The project folder is missing, is not a git repository, has no commit, or is on a network share (Windows). A share mounted on Linux or macOS is not told apart from a local folder.
- The program is not found, is on a network share (Windows), or is larger than 512 MiB.
- Local Only or Airplane Mode is on and the model is not on this computer.
- The model costs money and was not ticked, paid models are turned off, or it has no price.
- A spending limit is set to nothing or cannot be read.

## Limits of this version

- A program the sandbox cannot load will not run. On Windows this includes many programs installed for one user only.
- A model at a custom address cannot be chosen.
