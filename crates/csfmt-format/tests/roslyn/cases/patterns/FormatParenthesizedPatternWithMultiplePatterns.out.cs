public class Goo
{
    public bool DoThing(Exception input)
    {
        if (input is not (
            { InnerException: null } or
            { Data: not null }
        ))
        {
            return false;
        }
    }
}