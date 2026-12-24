import { createContext } from 'react';

// A menu rendered in a body portal must sit above its owning dialog.
export type DialogLayer = 'default' | 'elevated';
export const DialogLayerContext = createContext<DialogLayer>('default');
