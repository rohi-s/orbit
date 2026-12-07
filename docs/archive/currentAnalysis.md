In this document i am going one by one with each screen/feature/element/ui/technology. and this is basically the analysis of teh current state and what i envision and how i want it to be implemented and all teh link it follows.
So i am starting with mobile phone, then i will go to laptop, and then if required seperately, i will go for the link between the two.


# Mobile Application
## Notifications
### Current state
- i see multiple sticky notifications.
- one is to make a new note. it does add a note as sticky notification.
- i see laptop commands, and say hellp, lock teh screen, works fine, only limited are needed.
- i see connection status, with clipboard option.
### Problem
- there are too many elements right now.
- the notes arent pushed to laptop in today's state.
- the laptop command - say hello is useless, what is playing is also useless as any playign media will be shown as another media card
### Fix
- we will keep a single notification. the individual notes we create one are fine, but, the new note, the laptop commands, the connected to laptop, should all be in one.
- the single notification will carry buttons to add new note, lock the laptop screen, send clipboard.
- any multilined note should show dot dot dot in its preview, right now it only shows the first line.
- also teh connection status can be shown in traffic light color. so that the notification look rich.

## Application
### home page
#### Current state
- no indicator ring
- no hibernate or shutdown button
#### Fix
- quick action button need to have more button of :
    - Lock laptop
    - dnd laptop
    - shutdown laptop
    - Toggle on/off the orbit node
    - toggle light
    - toggle fan
- the above buttons will be placed in the third row, as small buttons, (6 columns)
- the wake button shortcut i explained to have of hibernate and shutdown should be replaced with sleep and hibernate respectively
- the media player should be multiple card based on the numebr of media players orbit is tracking. can be swiped to view that card quick action
- i dont see teh image of the playing media in teh small card.
- teh laptop volume bar should change its theme to be a thicker bar, with liquid kind of filling, that there is no circle that we drag today- you get it?
- also the speaker icon on the same volume card should change based on the percentage of the volume, like its single arc today, it should increase its bar as volume goes us. also when tapped on it, it should mute and unmute the laptop volume

### Media page 
- in this, the list of source playing kind of shuffles themselves based on teh playing media. but i want to keep their position fixed once they are in the list.
- also we will change the laptop volume bar here as well, like i mentioned above.
- just below the player card and above the text ' tap to control a different source' we will have a control card. it will have controls such as - play all media, pause all media
- also we need to have control for clsoe current media (can be done by closign the tab, right?), button to mute unmute current media, and to increase or decrease volume by certain percent.
- the control in teh above two poitns will be in teh same card in same row, just we will have 2 bubbles to differenciate global vs spefic shortcuts.
- another thing is that when i open a keyboard when i press on search and play, it overlays on certain elements, but instead teh screen components should move up, right?
- also when i press button to search, it should atleast show searching indication.

### Trackpad
- the triple touch needs to be implemented
- the double tap to enter and triple tap to shift plus enter also needs to be implemented.
- openenign of keyboard here also makes the screen elements to hide. fix it please.

### Lights page
- it is not accessible when i am not connected to them. i cannot review them much righ tnow. but yes, they were not avaiable even if when my laptop was off. it shouldnt happen.

### others
- screen mirroring needs refinement
- a joystick control
- audio routign action button

# Laptop
- the pop up, the barycentre, and many more is to be implemented. and fixed.
- i want a sticky note type thing whenever a note is added by phone, and also an option to add a note that will be shared with the phone.
- teh notification dismissed themselveds when we click on them instead of their buttons. can we fix it, by, if we tap on notificatoin instead, it should open teh pop up of the capsule, or the folder, whatever is feasable.
- also teh snome capsule should show the current playing (the most recetn one played) media name on it, as shown in artifact. okay?
- option to trigger phone screen mirroring.






# TL
nothign is limited to these, and it definitely much more than this. this was only a quick ananlysis.