import { DurableObject } from "cloudflare:workers";

// Counts the visits to each path.
export class Counter extends DurableObject {
  async visit() {
    const visits = ((await this.ctx.storage.get("visits")) ?? 0) + 1;
    await this.ctx.storage.put("visits", visits);
    return visits;
  }
}

export default {
  async fetch(request, env) {
    const { pathname } = new URL(request.url);
    const visits = await env.COUNTER.getByName(pathname).visit();
    return new Response(`Hello! Visit ${visits} to ${pathname}\n`);
  },
};
