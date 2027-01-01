import type { ComponentChildren } from 'preact';
import { useEffect, useState } from 'preact/hooks';
import { OverflowMenu } from '../shared/OverflowMenu';
import { isMenuKey, useObjectMenu } from '../shared/useObjectMenu';
import type { ViewportPoint } from '../../hooks/useAnchoredPopover';
import { readAppsById } from '../../store/actions/appsById';
import { appById } from '../../store/appsById';
import { widgetCardSize } from '../../store/widgetCardSizes';
import { rememberedWidgetSize, rememberWidgetSize } from '../../store/widgetSizeSuggestions';
import type { App, WidgetSize } from '../../store/types';
import { widgetInstanceKey, type WidgetParams } from '../../utils/widgetParams';
import { widgetRefusal } from '../../utils/widgetEmbed';
import { fitWidgetSize, widgetBoxCss } from '../../utils/dashboardGeometry';
import type { WidgetMenuTarget } from './WidgetMenu';
import { WidgetMenuItems } from './widgetMenuChunks';
import { WidgetBox } from './WidgetBox';
import { useVideoSize } from './useVideoSize';

export const WIDGET_UNAVAILABLE_TEXT = 'This widget is not available';

function asSentence(reason: string): string {
  const capped = reason.charAt(0).toUpperCase() + reason.slice(1);
  return /[.!?]$/.test(capped) ? capped : `${capped}.`;
}

export function UnavailableWidget({ appId, stamp, reason }: { appId?: string; stamp?: string; reason?: string }) {
  return (
    <div class="inline-widget inline-widget-gone" data-event-id={stamp} data-inline-widget={appId}>
      {WIDGET_UNAVAILABLE_TEXT}
      {reason && <div class="inline-widget-gone-reason">{asSentence(reason)}</div>}
    </div>
  );
}

function WidgetCard({ style, stamp, target, frame }: {
  style: Record<string, string>;
  stamp?: string;
  target: WidgetMenuTarget;
  frame: (onMenu: (at?: ViewportPoint) => void) => ComponentChildren;
}) {
  const [card, setCard] = useState<HTMLDivElement | null>(null);
  const menu = useObjectMenu();
  const onMenu = (at?: ViewportPoint) => {
    if (card) menu.open(card, at);
  };
  return (
    <div
      ref={setCard}
      class={target.size === 'xl' ? 'inline-widget inline-widget-xl' : 'inline-widget'}
      role="group"
      aria-label={target.name || undefined}
      aria-haspopup="menu"
      tabIndex={0}
      style={style}
      data-event-id={stamp}
      data-inline-widget={target.appId}
      {...menu.press}
      onClickCapture={menu.onClick}
      onKeyDown={(e) => {
        if (!card || !isMenuKey(e)) return;
        e.preventDefault();
        menu.open(card);
      }}
    >
      {frame(onMenu)}
      <OverflowMenu
        ariaLabel={`${target.name} widget actions`}
        hostOpener={{ ref: menu.opener, trigger: false }}
        itemsChunk={WidgetMenuItems}
        items={(ctx) => <WidgetMenuItems ctx={ctx} target={target} />}
      />
    </div>
  );
}

type InlineWidgetProps = {
  threadId: string;
  appId: string;
  params?: WidgetParams;
  label?: string;
  eventId?: string;
  stamped?: boolean;
  refusal?: (app: App) => string | null;
};

export function InlineWidget(props: InlineWidgetProps) {
  const instance = widgetInstanceKey(props.appId, props.params);
  return <InlineWidgetInstance key={instance} instance={instance} {...props} />;
}

function InlineWidgetInstance({ instance, threadId, appId, params, label, eventId, stamped = false, refusal = widgetRefusal }: InlineWidgetProps & { instance: string }) {
  const suggested = rememberedWidgetSize(instance);
  const stamp = stamped ? eventId : undefined;
  const read = appById(appId);
  useEffect(() => {
    if (read.status === 'not-loaded') void readAppsById([appId]);
  }, [read.status, appId]);
  const app = read.status === 'loaded' ? read.data : undefined;
  const sizes = app?.sizes ?? [];
  const reason = read.status === 'failed'
    ? read.error
    : app === null
      ? `No widget '${appId}' exists.`
      : app ? refusal(app) ?? (sizes.length === 0 ? `Widget '${appId}' declares no sizes.` : null) : null;
  const picked = widgetCardSize(threadId, appId, params);
  const cached = suggested && sizes.includes(suggested) ? suggested : undefined;
  const video = useVideoSize(instance, reason || picked || cached ? undefined : app ?? undefined, params);
  if (reason !== null) {
    return <UnavailableWidget appId={appId} stamp={stamp} reason={reason} />;
  }
  if (!app || video.waiting) return null;
  const dashboardSize = picked ? fitWidgetSize(picked, sizes) : sizes[0];
  const size = picked ? dashboardSize : cached ?? video.size ?? dashboardSize;
  const onPreferSize = (suggestion: WidgetSize) => {
    if (picked !== undefined || !sizes.includes(suggestion) || suggested === suggestion) return;
    rememberWidgetSize(instance, suggestion);
  };
  const target: WidgetMenuTarget = {
    threadId,
    appId,
    params,
    label,
    name: label ?? app.name,
    reusable: app.reusable ?? false,
    originPluginId: app.origin_plugin_id,
    builtIn: app.built_in ?? false,
    sizes,
    size,
    dashboardSize,
  };
  const box = widgetBoxCss(size);
  return (
    <WidgetCard
      style={{ '--widget-box-width': box.width, '--widget-box-height': box.height }}
      stamp={stamp}
      target={target}
      frame={(onMenu) => (
        <WidgetBox
          appId={appId}
          params={params}
          reveal={app.reveal}
          place="inline"
          size={size}
          transparent={app.transparent}
          onMenu={onMenu}
          onPreferSize={onPreferSize}
        />
      )}
    />
  );
}
