class Program
{
    static void Main()
    {
        if (true)
        {
            if (true)   // This multiline statement does not directly impact the other nested statement
            {
                return;
            }
            else
            {
                return;
            }
        }
        else if (false)
        {
            return;
        }
    }
}