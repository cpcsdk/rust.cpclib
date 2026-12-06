/**
 * When a red dot's condition is written to its `BREAKPOINT` directive: the
 * part of the gutter sync (`breakpointSync.ts`) that decides, kept apart from
 * VS Code so it can be tested alone.
 *
 * A condition is told only when it is the dot's own news - a new dot with one,
 * or a dot whose condition changed. A dot touched otherwise (enabled, given a
 * hit count) says nothing about it: the directive keeps what its source says,
 * a condition typed there by hand included, and a commented directive brought
 * back keeps its own.
 */

/** A dot's condition as the sync compares it: trimmed, none when empty. */
export function normalizedCondition(condition: string | undefined): string | null {
    return condition?.trim() || null;
}

/**
 * What to tell the language server about a dot's condition: the condition
 * (`string`), that it has none any more (`null`), or nothing (`undefined`: the
 * directive's condition is left as it is).
 *
 * `known` is the dot's condition when last seen, `undefined` for a dot not
 * seen before (new, or kept by VS Code from another session).
 */
export function conditionToTell(
    enable: boolean,
    condition: string | null,
    known: string | null | undefined,
): string | null | undefined {
    if (!enable) { return undefined; }
    if (known === undefined) { return condition ?? undefined; }
    return condition !== known ? condition : undefined;
}

/**
 * The arguments of `cpclib.breakpointEdit`: the condition only when there is
 * something to tell (an older server takes the first three alone).
 */
export function breakpointEditArguments(
    uri: string,
    line: number,
    enable: boolean,
    told: string | null | undefined,
): (string | number | boolean | null)[] {
    return told === undefined ? [uri, line, enable] : [uri, line, enable, told];
}

/** A dot as the sync sees it: its id and its condition. */
export interface DotCondition {
    id: string;
    condition: string | null;
}

/** The dots' conditions when last seen, by id. */
export class DotConditions {
    private readonly known = new Map<string, string | null>();

    /**
     * Take in a change of the dots, and return what was known before it -
     * what the change is compared with.
     */
    apply(change: { added: DotCondition[]; changed: DotCondition[]; removed: DotCondition[] }): Map<string, string | null> {
        const before = new Map(this.known);
        for (const dot of [...change.added, ...change.changed]) { this.known.set(dot.id, dot.condition); }
        for (const dot of change.removed) { this.known.delete(dot.id); }
        return before;
    }

    /** Remember dots as they are now (those VS Code kept from the last time). */
    seed(dots: DotCondition[]): void {
        for (const dot of dots) { this.known.set(dot.id, dot.condition); }
    }
}
