import { launch } from './cdp.mjs';
import { readFileSync } from 'node:fs';
const b = await launch({ dpr: 1 });
const data = 'data:image/png;base64,' + readFileSync(process.argv[2]).toString('base64');
const out = await b.eval(`new Promise((res) => { const img = new Image(); img.onload = () => { const c = document.createElement('canvas'); c.width = img.width; c.height = img.height; const x = c.getContext('2d'); x.drawImage(img, 0, 0); const pts = [[195,10],[195,30],[195,44],[195,50],[195,60],[30,22],[360,20]]; res(JSON.stringify({ size: [img.width, img.height], px: pts.map(p => p.join(',') + ' => ' + Array.from(x.getImageData(p[0], p[1], 1, 1).data).slice(0,3).join(',')) })); }; img.src = ${JSON.stringify(data)}; })`);
console.log(out); await b.close(); process.exit(0);
