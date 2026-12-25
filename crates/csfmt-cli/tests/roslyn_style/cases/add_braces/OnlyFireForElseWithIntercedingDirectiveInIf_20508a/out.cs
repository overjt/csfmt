#define test
class Program
{
    static void Main()
    {
#if test
        if (true)
#endif
            return;
        else
        {
            return;
        }
    }
}