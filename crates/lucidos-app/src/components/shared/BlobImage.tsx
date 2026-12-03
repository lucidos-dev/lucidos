import { ImageFrame, type ImageFrameProps } from './ImageFrame';

type BlobImageProps = Omit<ImageFrameProps, 'compact'>;

export function BlobImage(props: BlobImageProps) {
  return <ImageFrame compact {...props} />;
}
