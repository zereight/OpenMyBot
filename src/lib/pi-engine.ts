export const PI_DRIVER = "piAgent";

export function isPi(instance: { driverKind: string }): boolean {
  return instance.driverKind === PI_DRIVER;
}
