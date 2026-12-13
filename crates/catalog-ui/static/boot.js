// Loads the WebAssembly module. Kept out of index.html so the Content
// Security Policy needs no inline script.
import init from './@JS@';
init({ module_or_path: '/assets/@WASM@' });
