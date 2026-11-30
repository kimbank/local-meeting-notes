import { StrictMode } from 'react';
import { createRoot } from 'react-dom/client';
import App from './App';
import PageZoom from './PageZoom';
import './styles.css';

createRoot(document.getElementById('root')!).render(
  <StrictMode>
    <App />
    <PageZoom />
  </StrictMode>,
);
