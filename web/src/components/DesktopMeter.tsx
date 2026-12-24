import { UsageMeterStrip, type UsageMeterStripProps } from './usage-meter/UsageMeterStrip';
import './desktopMeter.css';

/** The phone's usage meter, as wide as the message box of the full layout. */
export function DesktopMeter({ contextUnknown, ...props }: UsageMeterStripProps & { contextUnknown: boolean }) {
  return (
    <div className="desktop-meter">
      {contextUnknown && <div className="desktop-meter-note">Context: not known yet</div>}
      <UsageMeterStrip {...props} />
    </div>
  );
}
