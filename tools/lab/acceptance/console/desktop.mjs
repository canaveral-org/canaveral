// Inputs go through the real X server, including Weston's nested X11 window.
// AT-SPI supplies the observations and locates controls for mouse input.
import { spawn } from 'node:child_process';
import fs from 'node:fs';
import { join } from 'node:path';
import dbus from 'dbus-next';
import { canCapture, flat, sayOpen } from './privacy.mjs';
import { command, ConsoleError, NotRun, tabTo, TrialError, typeVerified, until } from './steps.mjs';

export { command, ConsoleError, NotRun, TrialError, until };

const displayName = ':77';
const westonWidth = 1280;
const westonHeight = 800;
const ACC = 'org.a11y.atspi.Accessible';
const REGISTRY = 'org.a11y.atspi.Registry';
const ROOT = '/org/a11y/atspi/accessible/root';
const PROPS = 'org.freedesktop.DBus.Properties';
const TEXT = 'org.a11y.atspi.Text';
const roleNames = {
  2: 'alert', 7: 'check box', 11: 'combo box', 16: 'dialog', 23: 'frame', 29: 'label',
  31: 'list', 32: 'list item', 33: 'menu', 34: 'menu bar', 35: 'menu item',
  37: 'page tab', 38: 'page tab list', 39: 'panel', 40: 'password entry', 43: 'button',
  44: 'radio button', 61: 'text entry', 62: 'toggle button', 69: 'window', 73: 'paragraph',
  75: 'application', 79: 'entry', 83: 'heading', 85: 'section', 88: 'link',
  98: 'list box', 110: 'landmark', 116: 'static', 129: 'button with a menu',
};

const call = async (bus, destination, path, iface, member, signature = '', body = []) =>
  (await bus.call(new dbus.Message({ destination, path, interface: iface, member, signature, body }))).body[0];
const matches = (value, wanted) => typeof wanted === 'string' ? value === wanted : wanted.test(value);
const interaction = /button|tab|entry|combo|check box|menu item|link/;

export class Desktop {
  constructor(display, work, artifacts) {
    this.display = display;
    this.work = work;
    this.artifacts = artifacts;
    this.home = join(work, 'home');
    const runtime = join(work, 'run');
    for (const dir of [this.home, runtime]) fs.mkdirSync(dir, { mode: 0o700 });
    this.env = { ...process.env, HOME: this.home, XDG_RUNTIME_DIR: runtime, XDG_SESSION_TYPE: display };
    for (const name of Object.keys(this.env)) {
      if (/^(?:CANAVERAL_|XDG_(?:CACHE|CONFIG|DATA|STATE)_HOME$|WAYLAND_DISPLAY$|DISPLAY$)/.test(name)) {
        delete this.env[name];
      }
    }
    this.xenv = { ...this.env, DISPLAY: displayName };
    this.children = [];
    this.secrets = new Set();
    this.retyped = 0;
    this.exposed = false;
  }

  start(program, args, env = this.env, log = 'desktop.log') {
    const fd = fs.openSync(join(this.work, log), 'a', 0o600);
    try {
      const child = spawn(program, args, { env, stdio: ['ignore', fd, fd] });
      child.on('error', () => {});
      this.children.push(child);
      return child;
    } finally { fs.closeSync(fd); }
  }

  output(program, args) {
    return command(program, args, { env: this.env, maxBuffer: 16 << 20 });
  }

  async inFreshHome(run) {
    await this.close();
    const original = this.home;
    this.home = this.env.HOME = fs.mkdtempSync(join(this.work, 'client-'));
    try { return await run(); }
    finally {
      try { await this.close(); }
      finally { this.home = this.env.HOME = original; }
    }
  }

  xdo(...args) {
    return command('xdotool', args, { env: this.xenv, timeout: 4000 });
  }

  async setup() {
    const framebuffer = process.env.CVL_CHOICE === 'looks' ? '2688x1536x24' : '1440x960x24';
    this.start('Xvfb', [displayName, '-ac', '-screen', '0', framebuffer, '-nolisten', 'tcp'], this.xenv);
    await until('Xvfb did not become ready', () => {
      try { return this.xdo('getdisplaygeometry'); } catch { return false; }
    }, { ErrorType: TrialError });
    if (this.display === 'wayland') {
      // XTEST and the nested seat must agree about shifted punctuation in a link.
      command('setxkbmap', ['-layout', 'us'], { env: this.xenv });
      const config = join(this.work, 'weston.ini');
      fs.writeFileSync(config, '[keyboard]\nkeymap_layout=us\nrepeat-rate=0\n');
      this.start('weston', ['--backend=x11', '--renderer=pixman', `--width=${westonWidth}`, `--height=${westonHeight}`,
        '--socket=wl-trial', `--config=${config}`], this.xenv);
      await until('Weston did not create its Wayland socket',
        () => fs.existsSync(join(this.env.XDG_RUNTIME_DIR, 'wl-trial')), { ErrorType: TrialError });
      this.env.WAYLAND_DISPLAY = 'wl-trial';
    } else {
      this.start('openbox', [], this.xenv);
      await until('Openbox did not become ready', () => {
        try {
          return !command('xprop', ['-root', '_NET_SUPPORTING_WM_CHECK'], { env: this.xenv }).includes('no such atom');
        } catch { return false; }
      }, { ErrorType: TrialError });
      this.env.DISPLAY = displayName;
    }

    try {
      this.session = dbus.sessionBus();
      const service = 'org.a11y.Bus';
      const busPath = '/org/a11y/bus';
      const address = await call(this.session, service, busPath, service, 'GetAddress');
      await call(this.session, service, busPath, PROPS, 'Set', 'ssv',
        ['org.a11y.Status', 'IsEnabled', new dbus.Variant('b', true)]);
      await call(this.session, service, busPath, PROPS, 'Set', 'ssv',
        ['org.a11y.Status', 'ScreenReaderEnabled', new dbus.Variant('b', true)]);
      this.bus = dbus.sessionBus({ busAddress: address });
      await call(this.bus, REGISTRY, ROOT, ACC, 'GetChildren');
    } catch { throw new TrialError('Could not initialize the desktop accessibility bus'); }
  }

  async applications() {
    try { return await call(this.bus, REGISTRY, ROOT, ACC, 'GetChildren'); }
    catch { throw new TrialError('Could not read the desktop accessibility registry'); }
  }

  async launch(fromMenu = false) {
    this.exposed = false;
    this.app = undefined;
    this.console = fromMenu
      ? this.start('gio', ['launch', '/usr/share/applications/com.canaveral.console.desktop'], this.env, 'console.log')
      : this.start('/usr/bin/canaveral-console', [], this.env, 'console.log');
    this.app = await until('The installed Console did not open an accessible window', async () => {
      for (const address of await this.applications()) {
        const [destination, path] = address;
        const name = await call(this.bus, destination, path, PROPS, 'Get', 'ss', [ACC, 'Name'])
          .catch(() => undefined);
        if (/canaveral/i.test(name?.value ?? '')) {
          const root = await this.read(address);
          if (root?.kids.length) return address;
        }
      }
      return null;
    }, { seconds: 30 });
    if (this.display === 'wayland') {
      // The window can have no title. This isolated X server has one child
      // of the size requested for Weston's output.
      const output = new RegExp(`^\\s*(0x[\\da-f]+).*\\s${westonWidth}x${westonHeight}[+-]\\d+[+-]\\d+\\b`, 'im');
      const window = await until('Weston did not map its nested output', () => {
        const windows = command('xwininfo', ['-root', '-children'], { env: this.xenv });
        return output.exec(windows)?.[1];
      }, { seconds: 5, ErrorType: TrialError });
      this.xdo('mousemove', '--window', window, String(westonWidth - 20), String(westonHeight - 40));
      this.xdo('windowfocus', '--sync', window);
    } else {
      this.xdo('search', '--onlyvisible', '--name', 'Canaveral Console', 'windowactivate', '--sync');
    }
    this.pid = await call(this.bus, 'org.freedesktop.DBus', '/org/freedesktop/DBus', 'org.freedesktop.DBus',
      'GetConnectionUnixProcessID', 's', [this.app[0]]).catch(() => undefined);
  }

  async read(address, depth = 0) {
    if (!address || depth > 65) return null;
    const [destination, path] = address;
    try {
      const get = (...args) => call(this.bus, destination, path, ...args);
      const [name, role, state, children] = await Promise.all([
        get(PROPS, 'Get', 'ss', [ACC, 'Name']), get(ACC, 'GetRole'), get(ACC, 'GetState'), get(ACC, 'GetChildren'),
      ]);
      const bit = index => Boolean((state[index >>> 5] >>> (index & 31)) & 1);
      const kids = await Promise.all(children.map(child => this.read(child, depth + 1)));
      return {
        address, name: name.value, role: roleNames[role] ?? `role ${role}`,
        focused: bit(12), focusable: bit(11), enabled: bit(8) || bit(24), selected: bit(23), checked: bit(4),
        kids: kids.filter(Boolean), complete: kids.every(child => child?.complete),
      };
    } catch { return null; }
  }

  tree() { return this.read(this.app); }

  nodes = async () => flat(await this.tree());

  async waitFor(wanted, role = /./) {
    return until(`${wanted} did not appear`, async () =>
      (await this.nodes()).find(node => matches(node.name, wanted) && role.test(node.role)));
  }

  async said() {
    return sayOpen(await this.tree(), { exposed: this.exposed, secrets: [...this.secrets] });
  }

  async has(wanted) {
    return (await this.nodes()).some(node => matches(node.name, wanted));
  }

  async key(...keys) {
    const pace = this.display === 'wayland' ? ['--delay', '35'] : [];
    this.xdo('key', '--clearmodifiers', ...pace, ...keys);
  }

  async focus(name, role = interaction) {
    await this.waitFor(name, role);
    // A button can be there before what was typed switches it on. Not every
    // control says whether it is on.
    await until('off', async () =>
      (await this.nodes()).some(node => matches(node.name, name) && role.test(node.role) && node.enabled), { seconds: 5 }).catch(() => {});
    return tabTo(this, name, node => matches(node.name, name) && role.test(node.role));
  }

  async press(name, role = /button|link|menu item/) {
    await this.focus(name, role);
    await this.key('Return');
  }

  async click(name, role = /button|tab|link/) {
    if (this.display === 'wayland') {
      // Weston window coordinates are relative to its surfaces, which need
      // not be the same as the Console window's origin.
      throw new NotRun('Mouse coordinates in nested Wayland need a verified surface origin');
    }
    const node = await this.waitFor(name, role);
    // Relative to the window. The toolkit takes its place on the screen from
    // an event that counts from the frame of the window manager.
    const data = await this.bounds(node);
    if (!data || data[2] <= 0 || data[3] <= 0) throw new TrialError('AT-SPI did not locate the control for a mouse click');
    const [x, y, width, height] = data;
    const { WINDOW } = this.windowGeometry();
    if (!WINDOW) throw new TrialError('The window manager did not identify the Console window');
    // Let X translate client coordinates across the window manager's frame.
    const place = [x + width / 2, y + height / 2].map(value => String(Math.round(value)));
    this.xdo('mousemove', '--window', WINDOW, ...place, 'click', '1');
  }

  bounds(node) {
    return call(this.bus, ...node.address, 'org.a11y.atspi.Component', 'GetExtents', 'u', [1])
      .catch(() => null);
  }

  windowGeometry() {
    return Object.fromEntries(this.xdo('search', '--onlyvisible', '--name', 'Canaveral Console', 'getwindowgeometry', '--shell')
      .split('\n').map(line => line.split('=')));
  }

  async resize(width, height) {
    const { WINDOW } = this.windowGeometry();
    this.xdo('windowmove', WINDOW, '32', '32', 'windowsize', '--sync', WINDOW, String(width), String(height));
    await until('The X11 window did not take the requested size', () => {
      const { WIDTH, HEIGHT } = this.windowGeometry();
      return Number(WIDTH) === width && Number(HEIGHT) === height;
    }, { seconds: 4, ErrorType: TrialError });
  }

  async fill(name, text, { secret = false } = {}) {
    const field = await this.focus(name, /entry/);
    if (secret) {
      this.exposed = true;
      this.secrets.add(text);
    }
    const masked = field.role === 'password entry';
    this.retyped += await typeVerified({
      name, text, masked,
      // Start at the original rate so readback can distinguish pacing from
      // the keymap and focus changes, which stay fixed through every retry.
      paces: this.display === 'wayland' ? [1, 10, 25, 45] : [1, 10, 25],
      type: async pace => {
        await this.focus(name, /entry/);
        this.xdo('key', '--clearmodifiers', '--delay', String(pace), 'ctrl+a', 'BackSpace');
        if (text) {
          command('xdotool', ['type', '--clearmodifiers', '--delay', String(pace), '--file', '-'], {
            env: this.xenv, input: text, stdio: ['pipe', 'ignore', 'pipe'], timeout: 90_000,
          });
        }
      },
      // Compare only in this process. AT-SPI is read-only and the observed
      // value never enters a diagnostic. Password fields can omit Text.
      read: () => masked ? this.length(field) : this.readEntry(field),
    });
  }

  readEntry(field) {
    if (field.role === 'password entry') throw new TrialError('A protected field cannot be read back');
    return call(this.bus, ...field.address, TEXT, 'GetText', 'ii', [0, -1]).catch(() => null);
  }

  /** How many characters a field holds, or null where it does not say. */
  async length(field) {
    const value = await call(this.bus, ...field.address, PROPS, 'Get', 'ss', [TEXT, 'CharacterCount']).catch(() => null);
    const count = value && typeof value === 'object' && 'value' in value ? value.value : value;
    return Number.isInteger(count) ? count : null;
  }

  // `expected` names what the picture must show. Without it, any window that
  // passes the privacy check is kept.
  async capture(name, expected, { directory = this.artifacts, windowOnly = false } = {}) {
    const safe = async () => {
      const root = await this.tree();
      return root?.complete && canCapture(root, { exposed: this.exposed, expected, secrets: [...this.secrets] });
    };
    if (!await safe()) return null;
    const file = `${name}.png`;
    // Keep an unapproved capture in the private work directory. Check again
    // in case the view changed between reading the tree and taking the image.
    const candidate = join(this.work, file);
    command('import', ['-window', windowOnly ? this.windowGeometry().WINDOW : 'root', candidate], { env: this.xenv });
    if (!await safe()) {
      fs.rmSync(candidate);
      return null;
    }
    fs.renameSync(candidate, join(directory, file));
    return file;
  }

  async close() {
    if (!this.app) return;
    try { await this.key('ctrl+q'); } catch {}
    try {
      await until('Console did not exit', async () =>
        !(await this.applications()).some(address => address[0] === this.app[0]),
      { seconds: 3, ErrorType: TrialError });
    } catch {
      if (this.pid) {
        try { process.kill(this.pid, 'SIGTERM'); } catch {}
      } else this.console.kill();
      await until('Console window remained after stopping the process', async () =>
        !(await this.applications()).some(address => address[0] === this.app[0]),
      { seconds: 4, ErrorType: TrialError });
    } finally {
      this.app = undefined;
      this.pid = undefined;
    }
  }

  async cleanup() {
    try { await this.close(); }
    finally {
      this.bus?.disconnect();
      this.session?.disconnect();
      for (const child of this.children.reverse()) child.kill();
    }
  }
}
