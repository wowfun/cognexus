import { mountCnxFloatApp } from "./app.js";
import { createTauriFloatIpc } from "./ipc.js";

const root = document.getElementById("cnx-float-root");
if (root) {
  const app = mountCnxFloatApp({
    root,
    ipc: createTauriFloatIpc(window),
  });
  void app.ready.catch((err: unknown) => {
    console.error("Failed to initialize CogNexus Float:", err);
  });
}
