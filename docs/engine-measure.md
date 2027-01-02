# Measure this model

On the Hardware & Models screen, below the llama.cpp server panel, the owner can
time the server that TOOL is running right now (see engine-host.md). It works
under Local Only: the server is on this computer.

## Measuring

One warm-up that is thrown away, then 3 rounds of:

1. a short prompt,
2. a long prompt,
3. the same long prompt again, which the prompt cache can serve.

The prompts are fixed text in TOOL's source. A short tag goes ahead of each,
right after TOOL's usual system prompt, so that an earlier call's cache does not
serve them: the warm-up, every round and every repeat have their own, and only
the long prompt's second sending has the same tag as its first. The server may
still take the system prompt from its cache. Each reply is limited to 128 tokens.
The calls are sent like any other model call.

Every row shows the middle value and the range of the 3 rounds:

* **Reading speed, writing speed and tokens from the prompt cache** come only
  from the figures the engine sends with its reply. When it sends none, the row
  says "unknown". Reading speed counts the tokens the server read, not the ones
  it took from its cache. It is given for the long prompt only: the short one is
  too few tokens to give a speed, and serves for writing speed and time. Where
  fewer than 64 tokens of the long prompt were really read, the row says
  "unknown: too few tokens were read to give a speed", and it is not compared.
* **Total time, measured by TOOL** is TOOL's own clock, from handing a call over
  (its checks before sending included) to the whole reply.

The long prompt has to fit the context of one slot. If it does not, it is
shortened and the size used is shown; if even that does not fit, the row says
that it was not measured.

## Other work during a measurement

A round is repeated once when the server reported other requests during it, or
TOOL sent another request to it (a chat turn, for instance). If that happens
again, the result says "Something else used the model while measuring". Where the
server does not report how busy it is, the result says that TOOL could not tell.

## Several requests at once

Agents, a phone and the desktop can ask one local model at the same time. Tick
**Also measure several requests at once** to see what each request gets then. It
is off unless ticked, and makes a measurement longer.

After the rounds above, TOOL sends 1, then 2, then 4 requests together, 3 rounds
each, never more at once than the slots the running server says it has. With 1
slot, or when the server does not say how many it has, this part is not run and
the result says why. Every request is a call like any other, with a fixed prompt
that gets a longer reply than the short one above.

Each level shows, per request, over all its calls:

* the writing speed the engine reported: middle value, slowest and fastest, and
  how many values these come from. A reply of fewer than 32 written tokens gives
  no speed;
* the total time by TOOL's clock: middle value and longest.

No sum of speeds is shown. A level says so when not all its requests were seen
being answered at the same time (by the server's own count, or by the call times
where it reports none), or when something else used the model. A disturbed round
is repeated once. If one request fails, the others of its round are ended, the
level says that it failed and why, and the other figures stay. **Cancel** ends
all of them.

In a comparison, a level is compared only when A and B have the same number of
slots and both have every value of it. A result without this part reads "not
measured".

## Comparing one changed setting

Pick exactly one setting and a value for B. After you confirm, TOOL measures the
running server (A), restarts it with the change (B), measures it, and starts your
old settings again. The old settings come back after success, a failure, Cancel
or a start of B that is refused. The saved settings of the model are not changed.
Replies being written end when the server restarts. A value out of range is
refused before anything is measured or stopped. When B fails or is cancelled,
the result keeps A's figures.

If going back fails, the result is marked **Old settings not restored**, gives
the reason, and the server is left as it is. If you stop or start the server
yourself during a comparison, your action stands: TOOL does not start your old
settings again, and the result says so. **Restart** on the server panel repeats
the last start that was asked for, which may be the one with the changed
setting; **Start** uses what you choose there.

In the result, a row whose ranges overlap says "No clear difference." Otherwise
it says how much faster or slower, longer or shorter B was. Nothing is compared
where a figure is unknown, the two used different long prompts, or something else
used the model. **Use B** saves all of B's settings for this model file and replaces the saved
ones, through the same route as the server panel. The saved vision file choice
stays as it is. TOOL never presses it for you.

## Stored figures

Each result is kept with the model file's SHA-256, the program and its version
and the settings, among them the vision file's SHA-256 if the server had one.
When the running server differs in one of these, the figures say "Measured with
another model file", "another program" or "other settings". A result from before
vision files has none, so it does not count for a server that runs with one.
Nothing is deleted by TOOL; **Remove** deletes one result. A measurement that was
running when TOOL ended reads "Ended early" and has no figures.

One measurement runs at a time. Closing the page does not stop it; **Cancel**
does. During a comparison Cancel can take a while: a start that is checking the
model file is finished first, and then the old settings are started again, which
checks the file once more.

## Routes

For the owner only: `GET` and `POST /api/engine-measure`, `POST
/api/engine-measure/cancel` and `DELETE /api/engine-measure/{id}`. A `POST`
names the model file's SHA-256 as the page saw it, and may carry `change` (one
setting) with `confirm_restart`, and `together` for several requests at once.

## Limits

This was tested with a stand-in program, not with a real llama-server.
