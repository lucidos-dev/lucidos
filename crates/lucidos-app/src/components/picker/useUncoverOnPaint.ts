import { useEffect } from 'preact/hooks';
import { dismissBootSplash } from '../../utils/bootSplash';

export function useUncoverOnPaint(painting: boolean) {
  useEffect(() => {
    if (painting) dismissBootSplash();
  }, [painting]);
}
