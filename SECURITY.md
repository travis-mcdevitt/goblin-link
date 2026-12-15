# Security

## What this software can do

Once a profile is paired, your Muse can ask the handheld to run commands. Which ones is up to
you, per profile, in **Settings**:

| Switch | What it allows | New profile |
|---|---|---|
| File reach | Its own folder, the SD card, or everything | Its own folder |
| Read files / Write files | Reading within that reach; writing in its own folder | On |
| Write outside own folder | Writing beyond its own folder, within File reach; owner-only | Off |
| Run shell commands | Anything the daemon's account can do | Off |
| Your commands | Command files you placed on the device (none are built in) | Off |
| Install its builds | Tools, apps and games your Muse made: No, Ask first, or Freely | Ask first |

Existing profiles keep their saved settings; older consent files without an install setting
keep installs disabled.

Things to know before you turn switches on:

- **The shell is not confined.** On the firmwares supported so far the daemon runs as root,
  so a profile with the shell on can read and change everything on the handheld, including
  other profiles' data. Leave it off unless you want exactly that.
- **Writing outside its own folder can change programs run as root**, including SD-card
  launcher scripts and paks. Treat "Write outside own folder" like the shell: only you can
  change it manually in Settings. Muse can see the switch and explain why it needs it, but
  cannot request a change or an hour-long grant. It starts off for existing profiles too.
- **File reach is enforced for the file commands only**, by resolving links and `..` and
  refusing the daemon's data, other profiles' folders and your command files at every level.
  At every level they also reach only plain files and folders: never a device, pipe or
  socket, nor `/proc`, `/sys` or a swap file in use, so "everything" cannot read a raw
  disk or the daemon's memory to get past those refusals. The daemon also turns off core
  dumps of itself.
- **What Muse installs is not confined either.** With "Install its builds" set to Ask first or Freely, your
  Muse can put programs on the handheld: tools it then calls, and apps and games listed in
  the launcher. A tool runs as root when Muse calls it; an app or game runs as root when you
  start it. So this switch reaches as far as the shell does. What it adds is a record and a
  gate: each profile can list and remove only what it installed, its tools are offered only
  to it, and with "Ask first" nothing is installed until you approve it on the handheld.
  The request appears in the chat as a card the handheld draws itself, saying what it is
  and what it runs, over two buttons; pressing one decides it and sends your answer to
  Muse as your message. Only that press installs anything: words in the chat, yours or
  Muse's, do not, and the replies Muse suggests are hidden while a request waits. What it
  runs is written so that each argument can be told from the next: one with a space, a
  quote or any character but letters, digits and `- _ . / = : , + @ %` is put in single
  quotes, as a shell would read it (`x 'a b'` is one argument, `x a b` two). A card
  with more words than the screen has room for (a long description, a long list of
  arguments) says "Cannot be shown whole" and offers only No, and so does such a card for
  a change to a setting. The same install also waits in Settings → Access, and its sheet
  there keeps the same rule: it offers Install only when it shows all of the request
  (every line of its name, its description and what it runs, each character one the
  screen shows); otherwise it says "Cannot be shown whole" and offers only No. The
  press answers only the request on that card: if Muse asks again under the same name, an
  answer to the earlier card installs nothing, and what is installed is checked again
  from the bundle's own manifest. Installed files are copied out of Muse's
  reach. Launchers start the installed entry point; programs must use their installed files
  rather than refer back to a writable staging copy. This is packaging, not confinement.
  Muse can read its own installed apps’ and games’ latest launch status and up to 64 KiB
  of output through `build.logs` when builds are enabled. This does not run the program or
  expose other profiles’ logs. Treat log text as untrusted program output. Turning the switch off stops its tools being
  called; it does not remove them or un-list apps (remove those in Settings → Access).
- **Muse can ask you to change a setting, and only ask.** It can see the settings (the
  app's preferences and its own permissions) and put a change to you. The question appears
  in the chat as a card the handheld draws, with Muse's reason, over buttons: B for no,
  A for yes, and, when it is a permission being widened, Y for an hour, after which
  the handheld puts it back by itself. Nothing changes until you press. Muse cannot ask
  for the widest permissions at all (the shell, writes outside its own folder, files anywhere
  on the device, installing without asking): those change only in Settings. After a no, it cannot ask about that
  setting again for a day. The press answers only the question on that card: if Muse asks
  again about the same setting, with another value or reason, an answer to the earlier
  card changes nothing, and the new question waits on its own card. A card is worth
  reading: Muse writes the reason on it, and the reason may have come from something it
  read.
- **A profile with the shell can leave things behind.** It can write a command file for
  "Your commands", which stays after the shell is turned off and is offered to
  every profile that has own commands on. Look in the commands folder after lending a
  profile the shell.
- **Muse is an AI agent.** It acts on what it reads, including text from the web and from
  messages. Treat anything you let it do on the device as something a stranger's text might
  one day talk it into.

## If the handheld is lost or stolen

**There is no lock.** The app has no PIN or password, and neither do the firmwares
supported so far. Whoever picks up the handheld can open the app and talk to your Muse as
you: read your conversations, and ask it to do anything it can do for you. If your Muse is
connected to other accounts (email, calendar, files, messaging, payments), those are within
reach too, through Muse. The same holds for someone who only takes the SD card, because the
tokens are on it (see below).

- Pair only accounts you would be willing to have exposed this way, and think about what
  each one is connected to.
- If the handheld or its card goes missing, **remove the device at once** in the Muse app
  on your phone (Settings → Devices). That is the only step that cuts it off. Then look
  through recent conversations and the connected accounts for anything you did not do.
- Treat the handheld like an unlocked phone that is signed in to everything.

## What is stored on the device

Under the app's data folder on the SD card, per profile: the device token and refresh token
for that Muse account, the SDK token if you added one, cached conversations and media, and
the command log. A profile paired with a Hermes Agent keeps its pairing there instead
(`hermes.json`: addresses, certificate fingerprint and device token), and the last list of
commands that Hermes offered (`hermes-commands.json`). The SD card is FAT: any program on the handheld can read these files, and
so can anyone who takes the card. Unpair a profile (in the app, and in the Muse app's device
list) before lending or selling the card.

## Pairing

A profile needs an SDK token before it can pair. The handheld takes it from your phone
through a page it serves on your Wi-Fi while the pairing screen shows a code to scan. That
page is plain HTTP and asks for nothing but the token (or, for a Hermes profile, its pairing link) and a name for the profile: while the screen is open, someone
already on the same network could read the token as it is sent, or send a token of their
own. It takes one token and then stops. Pair on a network you trust.

Pairing uses the SDK's "community" mode. It keeps the exchange private from someone merely
listening, but it does not prove to the handheld that it is talking to your phone: someone
within Bluetooth range, actively interfering during the minute you pair, could intercept
it. Pair somewhere you trust. Whoever pairs also names the servers the handheld then sends
its tokens to. The handheld takes only Muse's own (`https://api.muse.ai`,
`https://hatch-api.meta.ai` and `hatch.metaaivm.com`, as the SDK does): a pairing that names
another is refused before any token is sent, and a saved pairing that names another is used
with Muse's default in its place.

## A profile paired with a Hermes Agent

A profile can use a self-hosted Hermes Agent in place of a Muse, through the Goblin Link
plugin for Hermes (`hermes-plugin/`). One profile has one agent. Everything above about
what an agent may do holds unchanged: the same commands, judged by the same switches of
that profile, with the same refusals. Hermes gets no way around them; its plugin only
forwards what Hermes asks, and the handheld decides.

What is different:

- **Pairing is one pasted link.** You ask your Hermes for it (`/goblinlink pair`, in a
  private chat) and paste it on the same page the handheld serves for an SDK token. The link
  holds where Hermes listens, the fingerprint of its certificate, and a code that works once
  for ten minutes. It is a password until it is used: that page is plain HTTP, so someone
  already on the same network could read the link as it is sent and use the code first,
  which makes them a full user of your Hermes; or send a link of their own, which pairs
  the profile with their Hermes. Pair on a network you
  trust; `/goblinlink devices` on your Hermes shows whether your handheld is the one paired.
- **The certificate is what the handheld trusts.** From then on it talks only to the machine
  that holds the key of the certificate whose fingerprint was in the link. Another machine at
  the same address is refused and reported, never paired with by itself.
- **The token is the handheld's whole identity towards Hermes**, and it is on the SD card
  with the rest of the profile (`hermes.json`). Whoever has the card can talk to your Hermes
  as that handheld until you unpair it there (`/goblinlink unpair`). Each profile is paired
  by itself, so a card can hold several: unpair every entry there with this handheld's name.
- **A paired handheld is a full user of your Hermes.** Whoever holds it can ask your agent
  for anything it can do on the machine Hermes runs on, and answers Hermes's own approval
  questions for that conversation. This is the mirror of the switches here: they protect the
  handheld from the agent, not the Hermes machine from whoever holds the handheld.
- **Hermes's questions are cards too.** The handheld draws them, with up to three answers.
  An approval's "no" is always the no button; what a card says is Hermes's own wording,
  and an answer goes back to that Hermes and nowhere else. A clarifying question can also
  be answered in words, while it is the card the chat shows (the oldest waiting there):
  what you type or say in that chat goes to Hermes as its answer, not as a new message.
  With any other card shown, or if the card you saw has gone or moved since, words are a
  new message. After you stop a reply, Hermes's further questions in it are not shown,
  and its approvals are answered no. The handheld never turns your words into an
  approval's answer itself. Hermes may: what you send reaches it as your message, and while
  an approval waits in that conversation it takes a typed `/approve` or `/deny`, or a plain
  word such as yes, ok, no or always (typed or said), as the answer, as it would from any
  of its clients; "always" allows that kind of command from then on, without asking. That can happen only
  when the handheld is not following the reply that asked (such as one that went on while the
  handheld was away, or a turn Hermes queued for later): then there is no card, and the
  approval comes as Hermes's own message with its `/approve` steps, or, if the handheld was
  away when it was asked, not at all; nothing checks it for being whole. A card is there only while its
  question can still be answered: it goes when the reply it was asked in ends (finished,
  failed or stopped), and the notice that announced it goes with it. It also goes as soon
  as Hermes stops waiting for the answer (it timed out, or was answered somewhere else),
  when the plugin can tell: it asks Hermes to say so, and a Hermes too old to say leaves
  the card up until the reply ends, where an answer to it does nothing. A press on a card
  that has gone is refused and tells Hermes nothing, and for a moment after a card goes
  the buttons under it do nothing at all, so a press meant for it is not taken for a
  reply.
- **A card lets you approve only what it showed you whole.** The handheld decides that itself,
  from what it drew, and does not take Hermes's word for it. An approval whose text does
  not all fit on its card at the screen and text size in use, or has a character the
  handheld has no font for, says "Cannot be shown whole" and has one answer, no. So does
  one the handheld could not keep whole when it arrived: longer than 2,000 characters, or
  with a character in it that no screen shows for what it is, which the handheld takes
  out (control characters, invisible ones such as joiners, tags, selectors and direction
  marks) or shows as a plain space (a tab, and spaces that are not the plain space, which
  read as a space where a shell sees part of a word). For that one the daemon passes on
  no yes, whatever asks it to. One selector is taken out without counting against an
  approval: the one right after the warning sign that opens it, which Hermes puts there
  only to ask for the sign's emoji look. A card never
  grows past the screen; a smaller text size shows more of a long one. Approve what the
  handheld cannot show from another chat with your Hermes. A clarifying question that
  does not fit says the same and keeps its answers: answering it approves nothing.
- **A card shows a command's lines as its own.** A line break in the text is a line on
  the card, with the spaces it begins with. A line too long for the card is carried over,
  and the part carried over has a mark in the margin: a hooked arrow where the text has a
  space there, three dots where it has none and a word simply goes on. A line with no
  mark is a line of the command. Spaces the card cannot stand for leave it not whole:
  at the end of a line (in a shell, a backslash before a line break joins two lines, and
  a backslash, a space and a line break does not), several where a line is carried over,
  and indentation wider than the card.
- **A Hermes speaks at your handheld's asking.** When replies to voice notes are spoken, the
  handheld sends the reply's words to your Hermes, which says them with the speech it is set
  up with (and pays for, if that costs). What comes back is played only if it is MP3, and
  for five minutes at most.
- **Reply buttons need no switch.** Either kind of agent may offer a row of replies for you
  to press (`handheld.suggest`). It changes nothing but that row, and pressing one only sends
  it as your message.
- **A Hermes chooses its own name and picture.** Its plugin gives it a tool for that
  (`handheld_identity`), and it may use it when it likes, without asking you. It changes
  only how the agent is shown on handhelds paired with it: not the handheld's profile, its
  switches or its commands. The handheld takes the name as text to show (one line of 64
  characters at most, no control characters) and the picture as a PNG of at most 1 MiB, which it decodes within
  the same size limits as any picture from an agent and keeps in the profile's folder. A
  picture it cannot fetch or read is not shown; the one before stays. One picture is
  fetched at a time, and one the agent has already replaced is not fetched at all.
- **A Hermes names the commands in its command sheet.** It sets only the names and the text
  that the sheet shows. Pressing one sends `/name` as your own message, as if you had typed
  it. The handheld does not hold a command back while Hermes replies: Hermes deals with it as
  with one sent from Telegram (runs it, queues it, or refuses it), and `/stop` and `/new`
  stop the reply, without asking again. A command Hermes does not know as its own (a skill's,
  a plugin's, or any other `/word`) may also stop the reply, as a message would, depending on
  Hermes's `busy_input_mode` (by default it interrupts). `/approve` and `/deny` are not in
  the sheet, and while a reply the handheld follows is under way the plugin refuses them
  typed too, so an approval that reply asks for is answered on its card, which offers yes
  only when it shows the whole command. At other times a typed `/approve` or `/deny` goes to
  Hermes as your message (see above). `/yolo` and `/approvals off` are in the sheet: they
  answer nothing waiting, but after them Hermes runs commands without asking at all.
- **No live calls, no history from the agent.** A Hermes profile has voice notes but no call,
  and the handheld's own copy of each chat is the only record it reads back.

## Reporting a problem

Please report security problems privately, through the repository's "Report a
vulnerability" (private advisory) feature, not in a public issue. Say what you found, how to
reproduce it, and which version. This is a spare-time project; expect a reply within a week
or two.

## Experimental incoming call video

Normal builds and ordinary voice calls use the existing Muse link. A build with
`live-video` requires a separate opt-in on the profile and a request from the
local UI. Only then can Muse supply a public media endpoint over the existing
voice session. The endpoint learns the handheld's network address. ICE checks
use UDP and TCP, and authenticated SRTP carries two-way Opus and incoming H.264.
No camera or outgoing video track is opened. Losing consent, the control link
or the pairing stops direct media. The call sends an end request after any
attempted JOIN. A new audio call requires confirmed cleanup after a failed JOIN.

The daemon passes encoded pictures through a same-user socket (0600). The UI
runs FFmpeg as a separate child with pipe input only. No media URL is opened.
A decoder failure restores the avatar. Closing the last UI still ends a call
so the microphone cannot stay on unattended.
