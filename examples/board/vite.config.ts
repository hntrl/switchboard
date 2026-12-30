import { defineConfig } from "vite";

import { api } from "./src/server.ts";

export default defineConfig({
  plugins: [api()],
  server: { port: 5173, strictPort: true },
});
