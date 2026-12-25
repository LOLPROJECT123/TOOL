# Downloading models

TOOL can search Hugging Face and download one public `.gguf` file into
`<data folder>/models/<owner>/<repo>/`.

On the page it is "Download a model", under the llama.cpp server. It searches
when you press Search, shows each file's size and the quantization its name says
("unknown" otherwise), and starts only after you tick the stated license. Pause
keeps what arrived; "Cancel download" removes the partial file, after a second
press. While a resume waits for its answer, "Stop checking" stops it. Closing
the page does not stop a download. If an answer is lost, the page
says it could not confirm, and shows what the gateway lists. It makes no claim
about free space, speed of the model or whether it fits in memory. The
gateway's Local Only lock stops downloads. The Local Only tick in the sidebar
is only for what is sent from the chat, and does not.

These are the gateway's routes. All of them are for the owner only.

It happens only when you ask. It needs no login and sends none. With Local Only
or Airplane Mode on, nothing is sent.

## What leaves your computer

Your search words are sent to huggingface.co. So are the names of the models and
files you ask about, and your network address, as with any download. TOOL sends
no cookies and no key, and names itself only as `TOOL`. Every host asked is
listed in the outgoing-connection log. TOOL does not keep your search words or
the results.

## Routes

| Route | Does |
|---|---|
| `POST /api/model-downloads/search` `{text}` | Up to 50 models that have GGUF files |
| `POST /api/model-downloads/files` `{repo}` | The newest revision, the stated license, and the files with size and SHA-256 |
| `POST /api/model-downloads` `{repo, revision, file, license_seen, accepted: true}` | Starts a download |
| `GET /api/model-downloads` | All downloads and their progress |
| `POST /api/model-downloads/{id}/cancel` | Stops the running one and keeps what arrived |
| `POST /api/model-downloads/{id}/resume` | Goes on with an unfinished one |
| `DELETE /api/model-downloads/{id}` | Forgets an unfinished one and removes its `.part` file. A finished model is never removed here |

## The license

The license shown is the one the publisher states. TOOL has not checked it and
gives no verdict on it. If none is stated it says "not stated". You accept what
you were shown; if it has changed by the time you start, nothing is downloaded
and the new one is shown. TOOL records the license, when you accepted it, and
the revision.

## The checks

- TOOL asks Hugging Face again, at exactly the revision you chose, for the size,
  SHA-256 and license.
- The data goes into a `.part` file. That file is not listed as a model and
  cannot be started.
- At the end TOOL checks the size, the SHA-256 of the file on disk and the GGUF
  structure. Only then does the file get its name, and only if nothing has that
  name already. The download is then "done". TOOL reads the file once more to
  record the SHA-256 Hugging Face listed, so that later checks compare with it.
- If the size or SHA-256 is wrong, or the file check refuses it, the `.part`
  file is removed.
- If TOOL was stopped just after the file got its name, resume checks the file
  and records it. A file there that does not match is left as it is, and the
  download is not called done; you can then remove the unfinished download. The
  same resume records a finished file whose SHA-256 was not recorded.

A matching SHA-256 says the file is the one Hugging Face listed. It does not say
the model is good or safe. A downloaded file gets no extra trust: it is checked
in full before each engine start, like any other.

## Stopping and going on

One download runs at a time. Turning on Local Only or Airplane Mode stops it and
keeps the part. After a restart of TOOL an unfinished download is "paused";
nothing starts by itself. Resume asks for the rest of the file; if the server
sends the whole file instead, TOOL starts from zero.

## Two TOOLs on one data folder

The one that downloads a file holds a lock on a `.part.lock` file beside it. The
other shows the download as "in use by another TOOL" and leaves it alone. On a
system without file locks this protection is missing: do not run two TOOLs on
one data folder there.

## What is refused

Gated or private models, files without a listed SHA-256, files that are not
`.gguf`, parts of a split model, names TOOL cannot safely use as file names,
folders under `models` that are links or junctions (to keep models on another
drive, `HARNESS_DATA_DIR` moves the whole data folder), files that are already
there, files over 200 GB, and downloads that would leave less than 10 GB free
(or 5 % of the disk, if that is less). If the free space cannot be read, TOOL
does not download.

## Limits

- Never yet tried against the real Hugging Face: the tests use a stand-in on the
  same computer.
- Only files at the top of a repository are offered, not files in its folders.
  A very long file list is cut after its first page.
- TOOL does not use a system proxy for these requests.
