export async function openMicrophone(audio = true) {
  const policy = document.permissionsPolicy || document.featurePolicy
  if (policy?.allowsFeature('microphone') === false) {
    throw new Error('This page blocks microphone access. Open Axon directly or enable microphone access in the hosting page’s permissions policy.')
  }
  try {
    return await navigator.mediaDevices.getUserMedia({ audio })
  } catch (cause) {
    const messages = {
      NotAllowedError: 'Allow microphone access for this site and for your browser in your device settings, then try again.',
      NotFoundError: 'No microphone was found. Connect or select an input device and try again.',
      NotReadableError: 'The microphone could not start. Check the selected input device and close any app using it, then try again.',
      OverconstrainedError: 'The selected microphone does not support the requested audio settings. Try another input device.',
    }
    throw new Error(messages[cause?.name] || `Could not open the microphone: ${cause?.message || 'device unavailable'}`, { cause })
  }
}
