import { Alert, Checkbox } from "@srelens/ui-kit";
import { plainText } from "./displayText";

/**
 * What an older version risks, and the box that accepts it (#563). `from` is the host's:
 * the installed version, or the highest it has verified a signature for, which the app may
 * have been removed since. The host refuses the change unless `from` is sent back.
 */
export function DowngradeWarning({ version, from, accepted, disabled, onAccept }: {
  version: string;
  from: string;
  accepted: boolean;
  disabled?: boolean;
  onAccept(accepted: boolean): void;
}) {
  return (
    <>
      <Alert tone="warn" title="Older version">
        {plainText(version)} is older than {plainText(from)}, which this app is or has been on here. It may bring back
        security problems fixed since.
      </Alert>
      <Checkbox checked={accepted} disabled={disabled} onChange={onAccept} label={`Go back to ${plainText(version)} anyway`} />
    </>
  );
}
