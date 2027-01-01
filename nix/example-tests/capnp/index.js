import { DurableObject } from "cloudflare:workers";

export class Counter extends DurableObject {
  async visit() {
    const visits = ((await this.ctx.storage.get("visits")) ?? 0) + 1;
    await this.ctx.storage.put("visits", visits);
    return visits;
  }
}

export default {
  async fetch(request, env) {
    return new Response(`${env.GREETING} ${await env.COUNTER.getByName("one").visit()}`);
  },
};
