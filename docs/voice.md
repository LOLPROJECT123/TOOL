# Voice

Voice runs on the computer running TOOL. It is off until you turn it on
(Settings → Voice, or the Settings button on the phone's Voice screen).

## Record on the Voice screen

Press **Record**, speak, then press **Stop**. The text appears in a box where you
can edit and copy it. Nothing is sent to a model or a chat.

- A recording is at most 60 seconds. At 60 seconds it ends and is sent.
- **Discard** throws a recording away without sending it. While the text is
  being written the sound has already been sent; **Discard** then makes the page
  drop the answer.
- If the page is hidden (another app or tab comes to the front), or the system
  takes the microphone (a call), the microphone is let go of. What was recorded stays on the page, and is sent only when you
  press **Send**.
- A second recording is added below the text already in the box.
- Signing out or pairing again removes the recording and the text.
- The browser asks for the microphone only after you press Record. Browsers give
  a microphone only over https or on the computer running TOOL.
- The page sends a 16 kHz mono WAV to your gateway, which gives it to Whisper.
  Only the owner can do this. It works with Local Only on: nothing is
  downloaded or sent to another address.
- The sound is not kept. It is a file with a random name in the
  `voice-recordings` folder of TOOL's data folder while Whisper reads it, and is
  removed afterwards, also when Whisper fails or takes too long. A file that
  stayed (after a crash, or a removal that failed) is removed at a later start
  or recording, once it is a few minutes old. The sound and the text are not
  logged.
- One recording is written down at a time.
- If the answer is lost on the way back, or Whisper cannot write it down, the
  page keeps the recording for one more try.

## Dictate into the message box

On the phone's Home, the microphone button next to the message box records the
same way. The text is added behind what is already typed. It is never sent by
itself; you read it and press **Send**.

- If Voice is off or Whisper is not set up, the button says "Speech to text
  isn’t ready" and offers the Voice screen. If this address or browser cannot
  record, it says that. The microphone is not asked for in either case.
- With several model files, the first press lets you pick one; press the
  microphone again to record. The choice is not saved.
- You can keep typing and sending while the text is being written. If you opened
  another chat meanwhile, the text is shown above the box with **Add it here**.
- Arriving text does not take the focus from another field or an open sheet,
  and your cursor stays where it is. For half a second after it arrives, **Send**,
  Enter, the queue buttons and **Send it again** do nothing, so that text you
  have not seen is not sent. **Stop** still stops the reply.
- A recording that waits (**Write it down** or **Try again**) stays while you
  press **Check again** after a set-up problem.
- Leaving Home discards a recording, unless it is already being written down:
  its text then goes into the draft. A hidden page or a call keeps it, unsent,
  as on the Voice screen. Signing out or pairing again discards it and any text
  not yet added.
- One recording at a time: the Voice screen and the message box share the
  microphone.
- Temporary chats have no microphone button: writing speech down puts the
  recording into a file on the computer for a moment.

## Set up Whisper

1. Install `whisper-cli` (whisper.cpp) and put it on the PATH of the computer
   running TOOL.
2. Put a model file named `ggml-….bin` in the `models` folder of TOOL's
   workspace. With several, you pick one on the Voice screen; the choice is not
   saved.

TOOL downloads neither of them.
