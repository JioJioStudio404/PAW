import path from 'node:path';
import { defineConfig } from 'vitest/config';

export default defineConfig({
    test: {
        environment: 'happy-dom',
        include: ['src/**/*.test.js'],
    },
    resolve: {
        alias: {
            // Runtime remaps "@cm" via the index.html import map (→ vendored CM6 bundle). Mirror it
            // here so any test that transitively touches the config editor can resolve it.
            '@cm': path.resolve(import.meta.dirname, 'src/vendor/codemirror.esm.js'),
        },
    },
});
