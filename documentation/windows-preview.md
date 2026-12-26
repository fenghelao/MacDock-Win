# MacDock-Win Windows preview

The x64 NSIS preview includes the desktop, ListRun, and a **Restore Windows taskbar** Start Menu shortcut. It runs on
Windows 11 with the Microsoft Edge WebView2 Runtime. The preview installer and its payload use a debug build with no
Authenticode signature. The desktop and its login service run without a console window.

The preview shares the application identifier `com.seelen.seelen-ui` and the login service with Seelen UI. Use an
isolated Windows 11 machine or VM for the install and uninstall tests when Seelen UI is already in use.

Press **Ctrl + Alt + A** to open Windows Snipping Tool. If another app already registered that combination, use **Ctrl +
Alt + Shift + A** for MacDock-Win. You can change the binding under **Settings → Shortcuts → Take a Region Screenshot**.

On a supported MSI MPG Z690 EDGE TI WIFI setup with the PawnIO driver, **Settings → General → Case fan** shows CPU
temperature, fan speed, and PWM output. Enable **Automatic fan speed** for the configured case fan channel. The desktop
service remembers the switch across restarts and returns control to the motherboard when switched off.

## Build the installer

Use the Windows x64 MSVC Rust toolchain and the .NET 8 SDK, and install the repository dependencies with `npm ci`. Stage
an authorized x64 ListRun build and its license. The staging script stores the files in a Git-ignored resource
directory.

```powershell
npx tsx scripts/prepare-listrun.ts 'C:\path\to\listrun.exe' 'C:\path\to\LICENSE'
powershell -NoProfile -File .\scripts\build-preview.ps1
```

The script embeds the frontend, builds the Windows binaries, and writes a `MacDock-Win_*_x64-setup.exe` installer and
its SHA-256 file under `target\debug\bundle\nsis`. The installer uses the WebView2 Runtime already installed on Windows.
Build dependencies and installer tooling may be downloaded on the build machine.

## Validate on Windows 11

1. Install on a fresh Windows 11 x64 system and confirm the installer and Start Menu show **MacDock-Win**.
2. Start MacDock-Win and sign out and back in with autostart enabled. Check that the Dock, toolbar, and ListRun work.
   Open ListRun from the toolbar and try an application search.
3. Install the same preview package over the existing one and check that the layout and user data are still available.
4. Run **Restore Windows taskbar** from the Start Menu and verify the Windows taskbar comes back. Restart MacDock-Win
   and verify the Dock can take over again.
5. Uninstall the preview with the app active. Check that the taskbar remains available and the preview's shortcuts and
   login task are removed.
