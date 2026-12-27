import { z } from "zod";

/** config.json `helper`: a connected instance and optionally one of its models. Stored config only, so a settings
 * request cannot set it; a mistyped entry reads as no helper rather than costing the whole config. */
export const helperStoredShape = {
  helper: z.object({
    instanceId: z.string().trim().max(200).optional(),
    model: z.string().trim().max(500).optional(),
  }).optional().catch(undefined),
};
export interface HelperConfig {
  helper?: { instanceId?: string; model?: string };
}

/** Goes into a CLI's argv: never a leading dash, no space or control character. */
export const ONE_OFF_MODEL_ID = /^[A-Za-z0-9][\x21-\x7e]*$/;
