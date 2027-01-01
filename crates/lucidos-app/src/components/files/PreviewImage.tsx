import { openImagePopup } from '../../store/store';
import { ImageFrame } from '../shared/ImageFrame';

export function PreviewImage({
  src,
  alt,
  onError,
  retry = true,
}: {
  src: string;
  alt: string;
  onError?: () => void;
  retry?: boolean;
}) {
  return (
    <ImageFrame
      frameClass="preview-image-frame"
      class="preview-image"
      src={src}
      alt={alt}
      retry={retry}
      onTerminalError={onError}
      role="button"
      tabIndex={0}
      onClick={() => openImagePopup(src)}
      onKeyDown={(e) => {
        if (e.key !== 'Enter' && e.key !== ' ') return;
        e.preventDefault();
        openImagePopup(src);
      }}
    />
  );
}
