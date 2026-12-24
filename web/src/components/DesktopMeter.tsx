import { UsageMeterStrip, type UsageMeterStripProps } from './usage-meter/UsageMeterStrip';
import './desktopMeter.css';

/** The phone's usage meter, as wide as the message box of the full layout. */
export function DesktopMeter(props: UsageMeterStripProps) {
  return (
    <div className="desktop-meter">
      <UsageMeterStrip {...props} sayUnknownContext />
    </div>
  );
}
