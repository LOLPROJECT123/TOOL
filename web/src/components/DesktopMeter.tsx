import { useLayoutEffect, useRef } from 'react';
import { roomAbove } from './meterText';
import { UsageMeterStrip, type UsageMeterStripProps } from './usage-meter/UsageMeterStrip';
import './desktopMeter.css';

/** The phone's usage meter, as wide as the message box of the full layout. */
export function DesktopMeter(props: UsageMeterStripProps) {
  const box = useRef<HTMLDivElement>(null);

  // The details measure up to the top of the page. Here a bar lies over that,
  // and would cover their Close button: they may only use the chat's column.
  useLayoutEffect(() => {
    const meter = box.current;
    const column = meter?.closest('.chat-wrap');
    const dock = meter?.parentElement;
    if (!meter || !column || !dock) return;
    const fit = () => {
      const room = roomAbove(meter.getBoundingClientRect().top, column.getBoundingClientRect().top);
      meter.style.setProperty('--meter-room', `${room}px`);
    };
    const seen = new ResizeObserver(fit);
    seen.observe(column);
    seen.observe(dock);
    return () => seen.disconnect();
  }, []);

  return (
    <div className="desktop-meter" ref={box}>
      <UsageMeterStrip {...props} />
    </div>
  );
}
