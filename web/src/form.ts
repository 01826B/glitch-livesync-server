export function submitted(event: Event) {
  const form = event.target as HTMLFormElement;
  const submitter = (event as SubmitEvent).submitter as HTMLButtonElement | null;
  return {form, action: submitter?.value, data: Object.fromEntries(new FormData(form)), reset: () => form.reset()};
}
