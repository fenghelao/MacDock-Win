import assert from "node:assert/strict";
import { test } from "node:test";
import {
  createDockWindowMatcher,
  findDockTrayIcon,
  getDockTrayExecutable,
  isDockTrayFlashing,
  isDockTrayRunning,
} from "./dockTray.ts";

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

test("a tray-only app is running while its visible icon has an owner, even without click metadata", () => {
  const trayOnly = { ...icon, uid: null, callbackMessage: null };
  assert.equal(isDockTrayRunning(pin, [trayOnly]), true);
  assert.equal(findDockTrayIcon(executable, [trayOnly]), undefined);
});

test("the running state clears when the tray icon disappears or loses its owner", () => {
  assert.equal(isDockTrayRunning(pin, [icon]), true);
  assert.equal(isDockTrayRunning(pin, []), false);
  assert.equal(isDockTrayRunning(pin, [{ ...icon, windowHandle: null }]), false);
  assert.equal(isDockTrayRunning(pin, [{ ...icon, isVisible: false }]), false);
});

test("running status accepts the app subdirectory but does not match another installation or app ID", () => {
  const runtime = { ...icon, executablePath: "D:\\Program Files\\Vendor\\Example\\app\\Example.exe" };
  const otherInstall = { ...icon, executablePath: "C:\\Vendor\\Example.exe" };
  const otherDirectory = { ...icon, executablePath: "D:\\Program Files\\Vendor\\Example\\tools\\Example.exe" };
  assert.equal(isDockTrayRunning(pin, [runtime]), true);
  assert.equal(isDockTrayRunning(pin, [otherInstall, otherDirectory]), false);
  assert.equal(isDockTrayRunning({ ...pin, umid: "Example.Profile" }, [icon]), false);
});

test("Feishu windows and tray icons match the launcher in the same install directory", () => {
  const feishu = { ...pin, path: "D:\\Apps\\Feishu\\Feishu.exe" };
  const runtime = { ...icon, executablePath: "\\\\?\\d:\\apps\\feishu\\app\\Feishu.exe" };
  const matcher = createDockWindowMatcher(feishu);
  assert.equal(matcher({ umid: null, process: { path: runtime.executablePath } }), true);
  assert.equal(isDockTrayRunning(feishu, [runtime]), true);
  assert.equal(findDockTrayIcon(getDockTrayExecutable(feishu)!, [runtime]), runtime);
  assert.equal(matcher({ umid: null, process: { path: "C:\\Apps\\Feishu\\app\\Feishu.exe" } }), false);
});

test("DingTalk windows and tray icons match the launcher through main/current_new", () => {
  const dingTalk = { ...pin, path: "D:\\Apps\\DingTalk\\DingtalkLauncher.exe" };
  const runtime = { ...icon, executablePath: "D:/Apps/DingTalk/main/current_new/DingTalk.exe" };
  const matcher = createDockWindowMatcher(dingTalk);
  assert.equal(matcher({ umid: null, process: { path: runtime.executablePath } }), true);
  assert.equal(isDockTrayRunning(dingTalk, [runtime]), true);
  assert.equal(findDockTrayIcon(getDockTrayExecutable(dingTalk)!, [runtime]), runtime);
  assert.equal(matcher({ umid: null, process: { path: "D:\\Apps\\DingTalk\\main\\other\\DingTalk.exe" } }), false);
});

test("executable aliases respect explicit app IDs and arguments while exact window matching still works", () => {
  const appId = "Example.Profile";
  const runtime = { umid: null, process: { path: "D:\\Program Files\\Vendor\\Example\\app\\Example.exe" } };
  const matchProfile = createDockWindowMatcher({ ...pin, umid: appId });
  assert.equal(matchProfile(runtime), false);
  assert.equal(matchProfile({ ...runtime, umid: appId }), true);
  assert.equal(matchProfile({ ...runtime, umid: "Example.Other" }), false);
  assert.equal(createDockWindowMatcher(pin)({ ...runtime, umid: appId }), false);

  const relaunch = { command: installedPath, args: ["--profile=work"], workingDir: null, icon: null };
  const matchArgs = createDockWindowMatcher({ ...pin, path: "C:\\Shortcuts\\Example.lnk", relaunch });
  assert.equal(matchArgs(runtime), false);
  assert.equal(matchArgs({ ...runtime, process: { path: installedPath } }), true);
});

test("isDockTrayFlashing matches direct, app-subdir, and secondary tray icons", () => {
  const runtime = {
    ...icon,
    sessionId: "runtime_1",
    executablePath: "D:\\Program Files\\Vendor\\Example\\app\\Example.exe",
  };
  const other = { ...icon, sessionId: "other_2", executablePath: "C:\\Other\\App.exe" };
  assert.equal(isDockTrayFlashing(pin, [icon, runtime, other], new Set()), false);
  assert.equal(isDockTrayFlashing(pin, [icon, runtime, other], new Set(["other_2"])), false);
  assert.equal(isDockTrayFlashing(pin, [icon, runtime, other], new Set(["runtime_1"])), true);
  assert.equal(isDockTrayFlashing(pin, [icon, runtime, other], new Set([icon.sessionId])), true);
  assert.equal(isDockTrayFlashing(pin, [{ ...runtime, isVisible: false }], new Set(["runtime_1"])), false);
});
