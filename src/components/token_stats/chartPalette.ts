/**
 * Validated data visualization color tokens for Token Stats.
 * All categorical and ordinal palettes are verified with dataviz/scripts/validate_palette.js
 * against light (#ffffff) and dark (#15161b) card surfaces.
 */

export const CATEGORICAL_LIGHT = [
    '#257de0', // blue
    '#f47230', // orange
    '#00b894', // aqua
    '#f2a600', // yellow
    '#ee7fac', // magenta
    '#008a17', // green
    '#6a4ce2', // violet
    '#ec4647', // red
] as const;

export const CATEGORICAL_DARK = [
    '#338ced', // blue
    '#e76624', // orange
    '#00a888', // aqua
    '#d28e05', // yellow
    '#e24d8b', // magenta
    '#0aac23', // green
    '#9887ef', // violet
    '#eb6263', // red
] as const;

/** Neutral gray for folded tail buckets ("Other") */
export const OTHER_SERIES_COLOR_LIGHT = '#71717a';
export const OTHER_SERIES_COLOR_DARK = '#71717a';

/** Validated sequential/ordinal blue steps (intensity levels 1..4) */
export const SEQUENTIAL_BLUE_LIGHT = [
    '#84b9f3',
    '#519ced',
    '#2370cd',
    '#0e3d7e',
] as const;

export const SEQUENTIAL_BLUE_DARK = [
    '#1757ac',
    '#2370cd',
    '#338ced',
    '#84b9f3',
] as const;

export interface ChartChromeTokens {
    surface: string;
    emptyCell: string;
    gridline: string;
    axis: string;
    textPrimary: string;
    textSecondary: string;
    borderHairline: string;
    accent: string;
    accentSoft: string;
    good: string;
    warning: string;
    serious: string;
    critical: string;
}

export const CHROME_LIGHT: ChartChromeTokens = {
    surface: '#ffffff',
    emptyCell: '#f1f3f5',
    gridline: '#e7e7e7',
    axis: '#c2c2c2',
    textPrimary: '#191919',
    textSecondary: '#666666',
    borderHairline: 'rgba(11, 11, 11, 0.10)',
    accent: '#257de0',
    accentSoft: '#dbeafe',
    good: '#0aac23',
    warning: '#fbb315',
    serious: '#f18a59',
    critical: '#dc3c3d',
};

export const CHROME_DARK: ChartChromeTokens = {
    surface: '#15161b',
    emptyCell: '#1f222a',
    gridline: '#2a2d37',
    axis: '#474747',
    textPrimary: '#efefef',
    textSecondary: '#9c9c9c',
    borderHairline: 'rgba(255, 255, 255, 0.10)',
    accent: '#338ced',
    accentSoft: '#172e4d',
    good: '#0aac23',
    warning: '#fbb315',
    serious: '#f18a59',
    critical: '#dc3c3d',
};

export function getChartChrome(isDark: boolean): ChartChromeTokens {
    return isDark ? CHROME_DARK : CHROME_LIGHT;
}

export function getCategoricalPalette(isDark: boolean): readonly string[] {
    return isDark ? CATEGORICAL_DARK : CATEGORICAL_LIGHT;
}

export function getSequentialBlue(isDark: boolean): readonly string[] {
    return isDark ? SEQUENTIAL_BLUE_DARK : SEQUENTIAL_BLUE_LIGHT;
}

/**
 * Text color inside a categorical fill block (white everywhere except dark ink on light yellow).
 */
export function getFillInkColor(fillHex: string): string {
    const normalized = fillHex.toLowerCase();
    if (normalized === '#f2a600' || normalized === '#fbb315' || normalized === '#84b9f3') {
        return '#0b0b0b';
    }
    return '#ffffff';
}

/**
 * Deterministic hash so entity color stays tied to entity identity rather than changing
 * when filtering or toggling series.
 */
function hashEntityKey(key: string): number {
    let hash = 2166136261;
    for (let i = 0; i < key.length; i++) {
        hash ^= key.charCodeAt(i);
        hash = Math.imul(hash, 16777619);
    }
    return hash >>> 0;
}

/**
 * Assigns categorical colors to a list of visible series keys (up to 7 real entities + optional Other).
 * Uses deterministic slot assignment with collision resolution so entities retain consistent hues
 * across filters without ever exceeding the 8-color categorical budget.
 */
export function buildEntityColorMap(
    entities: string[],
    otherLabel: string,
    isDark: boolean
): Record<string, string> {
    const palette = getCategoricalPalette(isDark);
    const otherColor = isDark ? OTHER_SERIES_COLOR_DARK : OTHER_SERIES_COLOR_LIGHT;
    const colorMap: Record<string, string> = {};
    const usedSlots = new Set<number>();

    // Sort non-other entities canonically so slot collision resolution is independent of rank
    const namedEntities = entities
        .filter((e) => e !== otherLabel)
        .slice()
        .sort((a, b) => a.localeCompare(b));

    for (const entity of namedEntities) {
        let slot = hashEntityKey(entity) % palette.length;
        let attempts = 0;
        while (usedSlots.has(slot) && attempts < palette.length) {
            slot = (slot + 1) % palette.length;
            attempts++;
        }
        usedSlots.add(slot);
        colorMap[entity] = palette[slot];
    }

    if (entities.includes(otherLabel)) {
        colorMap[otherLabel] = otherColor;
    }

    return colorMap;
}
