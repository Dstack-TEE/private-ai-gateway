/**
 * A failure whose message was written for the user: an API error the backend
 * answered, or a check the window made. Transports create it only for the
 * backend's `{code, message}` answers.
 */
export class AuthoredError extends Error {}

/** A web UI request refused because the session ended; the window returns to sign-in. */
export class SessionEndedError extends AuthoredError {}

/**
 * What an unexplained failure says: what to try, and where to go when it
 * persists, as the page error notice (`route-error.tsx`) does.
 */
const FALLBACK_MESSAGE = "The operation could not complete. Try again. If it keeps happening, export diagnostics from Settings and report the problem.";

/** The message of a failed call; only an authored message is shown as it is. */
export function errorMessage(error: unknown): string {
  return error instanceof AuthoredError && error.message ? error.message : FALLBACK_MESSAGE;
}
