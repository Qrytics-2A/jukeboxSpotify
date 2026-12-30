import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import ts from 'typescript';

const source = readFileSync(new URL('../src/pixels.ts', import.meta.url), 'utf8');
const js = ts.transpile(source, { target: ts.ScriptTarget.ES2022, module: ts.ModuleKind.ESNext });
const { rasterCube, readFinish, original, panelOffset, layoutPets, controlColor, padSprite, iconPadSprite, knobSprite } = await import('data:text/javascript;base64,' + Buffer.from(js).toString('base64'));
const size = 640;
const cube = rasterCube(size);

for (const width of [90, 113, 150, 199, 200, 204, 250, 300, 400, 640]) {
	test('Solid cube and transparent exterior at width ' + width, () => {
		for (let y = 0; y < width; y++) {
			for (let x = 0; x < width; x++) {
				const u = Math.floor((x + 0.5) * size / width);
				const v = Math.floor((y + 0.5) * size / width);
				const offset = (v * size + u) * 4;
				const inside = Math.abs(2 * u + 1 - size) + 2 * Math.abs(2 * v + 1 - size) < 2 * size;
				assert.equal(cube[offset + 3], inside ? 255 : 0);
				if (inside) assert.ok(cube[offset] > 0);
			}
		}
	});
}

test('Disc slot and shaded sides align with controls', () => {
	const red = (x, y) => cube[(y * 20 * size + x * 20) * 4];
	assert.equal(red(16, 7.5), 16);
	assert.equal(red(16, 8.5), 29);
	assert.equal(red(8, 12.5), Math.round(0x24 * 0.88));
	assert.equal(red(24, 12.5), Math.round(0x24 * 0.7));
});

test('Appearance saves, resets and rejects damaged settings', () => {
	const custom = { color: '#2299ee', tint: 85, brightness: 122, shading: 65 };
	assert.deepEqual(readFinish(JSON.stringify(custom)), custom);
	for (const raw of [null, '{', '{}', JSON.stringify({ ...custom, shading: 201 }), JSON.stringify({ ...custom, color: 'bad' })]) {
		assert.deepEqual(readFinish(raw), original);
	}
	assert.deepEqual(rasterCube(96, { ...custom, ...original }), rasterCube(96));
});

test('Each adjustment changes the texture without adding holes', () => {
	const base = rasterCube(192);
	for (const change of [{ tint: 100, color: '#4488ff' }, { brightness: 50 }, { shading: 0 },
		{ color: '#000000', brightness: 50, tint: 100, shading: 200 }, { color: '#ffffff', brightness: 160, tint: 100 }]) {
		const pixels = rasterCube(192, { ...original, ...change });
		assert.notDeepEqual(pixels, base);
		for (let i = 3; i < pixels.length; i += 4) assert.equal(pixels[i], base[i]);
	}
});

test('All wooden controls follow tint and preserve original colors on reset', () => {
	const sprites = [...padSprite('next'), ...iconPadSprite('cog'), ...iconPadSprite('spotify'), ...knobSprite()];
	for (const { c } of sprites) {
		assert.equal(controlColor(c, original), c);
		const blue = controlColor(c, { ...original, color: '#0044ff', tint: 100 });
		assert.ok(parseInt(blue.slice(5), 16) > parseInt(blue.slice(1, 3), 16));
	}
});
test('Pet sides are stable through the middle, including a shared monitor seam', () => {
	for (const swap of [true,false]) {
		for (let x=250;x<3800;x+=5) {
			const [cat,wolf] = layoutPets(3,swap,200,x,4100-x);
			assert.equal(cat.onRight, swap);
			assert.equal(wolf.onRight, !swap);
		}
		const [cat,wolf]=layoutPets(3,swap,200,105,1200);
		assert.ok(cat.pair && wolf.pair && cat.onRight && wolf.onRight);
		assert.notEqual(cat.outer,wolf.outer);
	}
});

test('Appearance stays beside the full box and pets on either side of the screen', () => {
	for (const width of [1152,1280,1440,1920,2560]) {
		for (const size of [90,150,200]) {
			for (const x of [size/2, width/2, width-size/2]) {
				const shift=panelOffset(size,x,width-x,1160);
				assert.ok(Math.abs(shift) - 136 >= 1.39 * size);
				assert.ok(Math.abs(shift) + 136 <= 572);
				assert.ok(x + shift - 136 >= 8 && x + shift + 136 <= width - 8);
			}
		}
	}
});
