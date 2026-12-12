import { definePlugin, host, log } from "@refmdio/plugin-sdk";

definePlugin((method, params) => {
  switch (method) {
    case "plugin.activate":
      log("TypeScript plugin activated!");
      return null;
    case "command.run":
      host.notify(
        "TypeScript Plugin",
        `Hello from TypeScript plugin (${String(params.command ?? "")})!`,
      );
      return { ok: true };
    default:
      throw new Error(`unknown method: ${method}`);
  }
});
