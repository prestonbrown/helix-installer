-- osascript mac.applescript PROCESS (text | click WORDS)
-- text: every label in the window; click: the first button whose name holds WORDS, waited for.
on nameOf(e)
	tell application "System Events"
		repeat with a in {"AXTitle", "AXDescription", "AXValue"}
			try
				set v to value of attribute a of e
				if v is not missing value and (v as text) is not "" then return v as text
			end try
		end repeat
	end tell
	return ""
end nameOf

on textOf(e)
	set t to my nameOf(e)
	if t is not "" then return t
	set out to ""
	tell application "System Events"
		try
			repeat with k in (UI elements of e)
				set out to out & my nameOf(k)
			end repeat
		end try
	end tell
	return out
end textOf

on run argv
	set p to item 1 of argv
	set act to item 2 of argv
	tell application "System Events" to tell process p to set frontmost to true
	repeat with i from 1 to 25
		tell application "System Events" to tell process p to set all to entire contents of window 1
		set out to ""
		repeat with e in all
			try
				tell application "System Events" to set r to role of e
				if act is "text" and r is "AXStaticText" then set out to out & my nameOf(e) & linefeed
				if act is "click" and r is "AXButton" and my textOf(e) contains item 3 of argv then
					tell application "System Events" to perform action "AXPress" of e
					return "clicked " & item 3 of argv
				end if
			end try
		end repeat
		if act is "text" and out is not "" then return out
		delay 1
	end repeat
	error "not found: " & (item -1 of argv)
end run
