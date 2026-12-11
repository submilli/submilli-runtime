import { SubOnly } from "@test/hidden";

/** Cross-package subclass inheriting from @test/hidden's SubOnly. */
export class BarrelSub extends SubOnly {}

/** Own global so the intermediate package has a non-empty runtime_globals map. */
export const sentinel: number = 1;
