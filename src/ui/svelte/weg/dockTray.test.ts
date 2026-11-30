import assert from "node:assert/strict";
import { test } from "node:test";
import { findDockTrayIcon, getDockTrayExecutable } from "./dockTray.ts";

const installedPath = "D:\\Program Files\\Vendor\\Example\\Example.exe";
const pin = { path: installedPath, umid: null, relaunch: null };
const executable = getDockTrayExecutable(pin)!;
const icon = {
  sessionId: "101aa_0",
  executablePath: installedPath,
  windowHandle: "65962_1234",
  uid: 0,
  callbackMessage: 32769,
  isVisible: true,
};

test("matches the full executable path across case, separators, and extended paths", () => {
  const otherInstall = { ...icon, executablePath: "C:\\Vendor\\Example.exe" };
  const extendedPath = { ...icon, executablePath: `\\\\?\\${installedPath}` };
  const forwardSlashes = getDockTrayExecutable({ ...pin, path: "d:/Program Files/Vendor/Example/example.exe" })!;
  assert.equal(findDockTrayIcon(forwardSlashes, [otherInstall, extendedPath]), extendedPath);
  assert.equal(findDockTrayIcon(executable, [otherInstall]), undefined);
});

test("supports a launcher with the runtime under app, preferring an exact path", () => {
  const runtime = { ...icon, executablePath: "D:\\Program Files\\Vendor\\Example\\app\\Example.exe" };
  const otherDirectory = { ...icon, executablePath: "D:\\Program Files\\Vendor\\Example\\tools\\Example.exe" };
  assert.equal(findDockTrayIcon(executable, [otherDirectory, runtime]), runtime);
  assert.equal(findDockTrayIcon(executable, [runtime, icon]), icon);
});

test("accepts tray icon UID zero and requires a visible icon with a callback and owner", () => {
  const unavailable = [
    { ...icon, isVisible: false },
    { ...icon, callbackMessage: null },
    { ...icon, uid: null },
    { ...icon, windowHandle: null },
  ];
  assert.equal(findDockTrayIcon(executable, []), undefined);
  assert.equal(findDockTrayIcon(executable, unavailable), undefined);
  assert.equal(findDockTrayIcon(executable, [...unavailable, icon]), icon);
});

test("keeps custom launch arguments and app IDs and requires an absolute executable path", () => {
  const relaunch = { command: installedPath, args: null, workingDir: null, icon: null };
  assert.equal(getDockTrayExecutable({ ...pin, path: "C:\\Shortcuts\\Example.lnk", relaunch }), executable);
  assert.equal(getDockTrayExecutable({ ...pin, path: "Example.exe" }), undefined);
  assert.equal(getDockTrayExecutable({ ...pin, path: "C:\\Shortcuts\\Example.lnk" }), undefined);
  assert.equal(getDockTrayExecutable({ ...pin, umid: "Example.Profile" }), undefined);
  assert.equal(getDockTrayExecutable({ ...pin, relaunch: { ...relaunch, args: ["--profile=work"] } }), undefined);
});
