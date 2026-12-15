// Alt-R: /read the agent in the focused terminal. Opened by the key, it hands
// the work to a window copy (which doesn't take the keyboard) and closes.
import { View, div } from "gpui-kit";
import { exec, focused, home, notify, openOverlay, closeOverlay, props, run } from "herdr";

const fail = (body) => notify({ title: "Limpid", body, level: "error" });

export default class LimpidRead extends View {
  init(_props, cx) {
    const p = props() ?? {};
    if (!p.terminal) {
      const f = focused();
      if (f?.terminal) {
        openOverlay({ mod: "limpid-read", kind: "window", frame: "none", width: 1, height: 1, props: { terminal: f.terminal, pane: f.pane } });
      } else {
        fail("No terminal is focused");
      }
      if (p.overlay) closeOverlay(p.overlay);
      return;
    }
    cx.spawn(async () => {
      try {
        await this.read(p);
      } catch (error) {
        fail(String(error));
      }
      if (p.overlay) closeOverlay(p.overlay);
    });
  }

  async read({ terminal, pane }) {
    const got = await exec("hc", ["get", terminal]);
    const info = JSON.parse(got.stdout || "{}");
    const agent = info.status?.app;
    if (!agent) return fail("No agent in this terminal");
    const cwd = info.foreground?.cwd ?? info.cwd;
    if (info.status?.state === "working") await exec("hc", ["wait", terminal], { timeout: 3600000 });
    const bin = `${home()}/.local/bin`;
    const r = await exec("sh", [`${bin}/limpid-herdr-read`, terminal, agent, cwd], { timeout: 60000 });
    const page = r.stdout.trim().split("\n").pop();
    if (r.code !== 0 || !page) return fail(r.stderr.trim().split("\n")[0] || "limpid-core failed");
    // A Limpid pane following this terminal opens the request itself.
    const dir = `${home()}/.cache/limpid/herdr`;
    await exec("sh", ["-c", 'mkdir -p "$1" && printf %s "$2" > "$3"', "sh", dir, JSON.stringify({ page }), `${dir}/${terminal}.json`]);
    const alive = await exec("sh", ["-c", 'echo $(( $(date +%s) - $(stat -c %Y "$1" 2>/dev/null || echo 0) ))', "sh", `${dir}/${terminal}.alive`]);
    if (Number(alive.stdout) < 25) return;
    run("pane.split", { direction: "right", pane, mod: "limpid", props: { page, agent: terminal } });
  }

  render() {
    return div();
  }
}
