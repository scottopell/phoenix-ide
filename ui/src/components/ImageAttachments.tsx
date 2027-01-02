import type { ImageData } from '../api';
import './ImageAttachments.css';

interface ImageAttachmentsProps {
  images: ImageData[];
  onRemove: (index: number) => void;
  disabled?: boolean;
}

export function ImageAttachments({ images, onRemove, disabled = false }: ImageAttachmentsProps) {
  if (images.length === 0) return null;

  return (
    <div className="image-attachments">
      {images.map((img, idx) => (
        <div key={idx} className="image-attachment">
          <img
            src={`data:${img.media_type};base64,${img.data}`}
            alt={`Attachment ${idx + 1}`}
            className="image-thumbnail"
          />
          <button
            disabled={disabled}
            className="image-remove"
            onClick={() => onRemove(idx)}
            aria-label="Remove image"
          >
            ×
          </button>
        </div>
      ))}
    </div>
  );
}
