/// <reference types="vite/client" />

interface ImportMetaEnv {
  /** `test` in the side-by-side test build (`.env.test`, docs/test-builds.md). */
  readonly VITE_BUILD_CHANNEL?: string;
}
