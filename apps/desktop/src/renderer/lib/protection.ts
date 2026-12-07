// Node runs `npm run check` on this file as is, so a value import names its file.
import { AuthoredError } from "./error-message.ts";
import { UNAVAILABLE_STATE } from "../../shared/contracts.generated.ts";
import type { AppState, ConfidentialProfile, VerificationCheck } from "../../shared/contracts";

/**
 * What the window shows when it cannot read the backend's state: an authored
 * reason, or the backend's own. Not the generic fallback, whose advice the
 * Overview card already gives.
 */
export function unavailableState(error: unknown): AppState {
  return error instanceof AuthoredError && error.message ? { ...UNAVAILABLE_STATE, error: error.message } : UNAVAILABLE_STATE;
}

export function profileIsAvailable(profile: ConfidentialProfile | undefined, state: AppState): boolean {
  return Boolean(profile && profile.credentialSaved && (profile.id !== state.activeProfileId || state.apiKeySaved));
}

export function hasLiveVerification(state: AppState): boolean {
  // The runtime admits a session only after sidecar verification and catalog loading.
  return state.protection.phase === "protected" && state.identity?.trustLevel === "hardware_verified";
}

export function activeProfile(state: AppState): ConfidentialProfile | undefined {
  return state.profiles.find((profile) => profile.id === state.activeProfileId);
}

const CHECK_TITLES: Record<string, string> = {
  "id-1": "Hardware attestation is genuine",
  "id-2": "Attestation is bound to this session",
  "id-3": "Service keys are current",
  "id-4": "Published service configuration matches the attestation",
  "id-5": "Private key stays inside the enclave",
  "id-6": "Connection uses the attested key",
  "receipt-1": "Receipt signature",
  "receipt-2": "Receipt matches verified service",
  "receipt-3": "Request bytes match receipt",
  "receipt-4": "Response bytes match receipt",
  "receipt-note": "Service request rewrite",
  "upstream-1": "Upstream inference was verified",
  "upstream-2": "Upstream session evidence",
};

/** What each check covers, without its outcome, for a line that says it did not pass. */
const CHECK_SUBJECTS: Record<string, string> = {
  "id-1": "Hardware attestation",
  "id-2": "Session binding",
  "id-3": "Service keys",
  "id-4": "Service configuration",
  "id-5": "Key custody",
  "id-6": "Attested connection",
};

/** A check's subject, such as "Service configuration"; its title where it has none. */
export function checkSubject(check: VerificationCheck): string {
  return CHECK_SUBJECTS[check.id] ?? checkTitle(check);
}

/** A verification check's name as the window shows it. */
export function checkTitle(check: VerificationCheck): string {
  return CHECK_TITLES[check.id] ?? check.title;
}

/**
 * A check's detail without the sentence that repeats its warning, for a view
 * that shows the warning on its own line. The detail joins its sentences with
 * ". " ("WARNING: TCB status … requires attention. TDX quote verified …").
 */
export function detailWithoutWarning(detail: string, warning: string): string {
  return detail.split(". ").filter((sentence) => !sentence.includes(warning)).join(". ");
}
