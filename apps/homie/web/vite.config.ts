import path from 'node:path';
import tailwindcss from '@tailwindcss/vite';
import react from '@vitejs/plugin-react';
import { defineConfig } from 'vite';

export default defineConfig({
  plugins: [react(), tailwindcss()],
  resolve: {
    alias: {
      '@': path.resolve(import.meta.dirname, 'src'),
    },
  },
  // Pre-scan all 4 dynamically imported Tauri window surfaces upfront so concurrent multi-window
  // startup in `tauri:dev` never hits mid-flight `504 Outdated Optimize Dep` races.
  optimizeDeps: {
    entries: [
      'index.html',
      'src/surfaces/pet/PetSurface.tsx',
      'src/surfaces/pet/PetTraySurface.tsx',
      'src/surfaces/pet/PetBubbleSurface.tsx',
      'src/surfaces/panel/PanelSurface.tsx',
    ],
  },
  clearScreen: false,
  server: {
    port: 1420,
    strictPort: true,
    fs: {
      allow: [
        import.meta.dirname,
        path.resolve(import.meta.dirname, '../../../extensions/ui/client'),
      ],
    },
    watch: {
      ignored: ['**/desktop/**', '**/core/**', '**/target/**'],
    },
  },
  build: {
    outDir: 'dist',
    emptyOutDir: true,
    target: 'es2022',
  },
});
