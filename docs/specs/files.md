# Spec: the Files page

Status: **built** (ROADMAP X29). An extension (`extensions/files`) whose page shows the files in
Irori's config folder ([config.md](config.md) §3), so an owner can look at, change, upload and
download them from any browser, without a terminal or a network share.

## 1. Who and where

- **Owners only.** Irori passes on no question from a regular user or an access token
  ([automations.md](automations.md) §B3), and the extension refuses them as well.
- **The config folder only.** Irori's data folder is out of reach: it holds the database, the setup
  code, certificates and extensions' private data. When the data folder is inside the config
  folder, it isn't shown; when they are the same folder, the extension doesn't start.

Irori doesn't isolate extensions: the operating system would let this one read whatever Irori can.
The limits here are in the extension's own code, and its tests try to get around them.

## 2. What may be done with each file

| Files | Shown | Opened, downloaded | Changed | Renamed, deleted |
|---|---|---|---|---|
| Hidden files (`.git`, `.gitignore`), links, pipes, Irori's temporary files | no | no | no | no |
| `secrets.toml`; names containing "secret"; private keys (`.key`, `.pem`, `.p12`, `.pfx`, `id_rsa…`) | by name, locked | no | no | no |
| `irori.toml`, `users.toml`, `backup.toml` | yes | yes | no | no |
| `dashboards/` | yes | yes | no | no |
| Irori's other files, `flows/*.json`, `extensions/*.toml` | yes | yes | yes | no |
| Everything else | yes | yes | yes | yes |

- `irori.toml`, `users.toml` and `backup.toml` decide who can reach the home and what happens to
  its backups. Irori's own page can't change most of them either ([config.md](config.md) §3.5).
- A dashboard changed here would be missing from the versions that Irori keeps of it. A flow changed
  here is in its versions, because the Automations extension keeps one of every change it finds.
- A folder with a locked file in it can't be renamed. Neither can a folder that Irori's data folder
  is in: after a restart, Irori would start with an empty one. Only an empty folder can be deleted.
- A folder can't be given the name of one of Irori's files, nor a file the name of one of its folders.
- A file in `flows/` that Automations can't read as a flow can be renamed and deleted, because
  Automations itself has no way to remove it.

**Secrets.** `secrets.toml` is recognised by its name in any capitals, and also when it is a hard
link or an exact copy under another name. **A password that someone typed into another file can't
be recognised**: it is shown like the rest of that file. Extensions' settings files don't hold
secrets ([config.md](config.md) §3.6).

**Paths.** A path is walked one folder at a time from the config folder, and no link is followed at
any step. `..`, empty parts and control characters are refused.

## 3. Saving

- A `.toml` or `.json` file that can't be read as TOML or JSON isn't saved, and the page names the
  line. Whether Irori accepts what it says is checked by Irori when it reads the file: a file it
  rejects changes nothing, and the reason is in the log ([config.md](config.md) §6).
- If the file changed since it was opened, the save is refused. The page offers to open the current
  file, or to save over it.
- Leaving with changes that aren't saved asks first, also when another page of Irori is opened or
  the tab is closed. Going Back out of the Files page doesn't ask.
- The page can be used while files are uploaded. An uploaded file is opened when the upload is done,
  unless something else was opened or typed meanwhile.
- A file is replaced as a whole, so nothing reads half of one. It keeps its permissions.
- Text files up to 512 KB can be edited. Files up to 25 MB can be uploaded, downloaded and deleted.
  In the Android app, downloads can be up to 1.5 MB.

## 4. Undoing

Before a file is changed, what it held is kept as a **version**. A deleted file goes to **Deleted
files**. Both can be looked at, restored, or deleted permanently, which is the way to remove a
password that was saved by mistake.

They are kept for 30 days, up to 100 MB each for versions and for deleted files, and up to 30
versions of one file. The oldest go first, and the one kept last always stays. A deleted file comes
back with the permissions it had. If another program changes a file while it is being deleted, the
file stays.

Kept files are in the
extension's private data, readable only by Irori's own user. Only changes made on this page are kept.

Irori's backups include that data ([backup.md](backup.md) §1), so a backup can grow by up to 200 MB,
and deleting something permanently here doesn't remove it from backups already made.

## 5. In Irori itself

- Changes made on this page are in the activity log with the person and the file's path (the end of a
  very long one), and after a rename also the new path, but never its contents
  ([access.md](access.md) §3.1). Opening and downloading are not.
- A page in Irori's frame can't save a file to the person's computer, so it asks Irori to, with the
  `download` op ([automations.md](automations.md) §B4).

## 6. Not here

Other folders (media, USB drives), access for regular users, searching in files, downloading a folder
as a ZIP, and Git.
