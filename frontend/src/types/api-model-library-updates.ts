import type {
  ModelFactFamily as DesktopModelFactFamily,
  ModelLibraryChangeKind as DesktopModelLibraryChangeKind,
  ModelLibraryRefreshScope as DesktopModelLibraryRefreshScope,
  ModelLibraryUpdateEvent as DesktopModelLibraryUpdateEvent,
  ModelLibraryUpdateNotification as DesktopModelLibraryUpdateNotification,
} from '@pumas/desktop-contract';

// Declared once by the backend (`/events/model-library-updates`) and generated;
// preload validates every pushed notification against that declaration.
export type ModelFactFamily = DesktopModelFactFamily;
export type ModelLibraryChangeKind = DesktopModelLibraryChangeKind;
export type ModelLibraryRefreshScope = DesktopModelLibraryRefreshScope;
export type ModelLibraryUpdateEvent = DesktopModelLibraryUpdateEvent;
export type ModelLibraryUpdateNotification = DesktopModelLibraryUpdateNotification;

/** A `list_model_library_updates_since` page has the notification's shape. */
export type ModelLibraryUpdateFeed = DesktopModelLibraryUpdateNotification;
